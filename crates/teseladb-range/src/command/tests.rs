//! Applying derived writes (026 T170, FR-065, FR-067, FR-068, FR-069, FR-070,
//! `contracts/derived-writes.md`): the rules every replica follows with a `DerivedWrite`, the
//! delivery of its vectors to the indexer with their version, and the embedding mark.

mod backfill;
mod copy;
mod mark;
mod stall;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_embed::derived::{Content, DerivedWrite, Header, Passage, Reason, TermPassage};
use teseladb_hlc::Hlc;
use teseladb_lsm::{Lookup, Lsm, LsmConfig};
use teseladb_multiraft::{ApplyCtx, StateMachine};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

use crate::command::{Command, Put};
use crate::sm::{
    Delivered, Delivery, EmbedCatalog, IndexShape, RangeOutput, RangeSm, StoredDerived,
};

const G: GroupId = GroupId(7);
const START: &[u8] = b"\x01a";
const END: &[u8] = b"\x01z";
const INDEX: u64 = 70;
const DEFINITION: u64 = 3;
const DIMS: usize = 2;
const DOCUMENT_TYPE: u8 = 1;
const MAX_ROUNDS: usize = 1000;

fn ts(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

/// An index of two dimensions whose field every document of the range has.
struct Catalog {
    shape: Option<IndexShape>,
}

impl EmbedCatalog for Catalog {
    fn shape(&self, index: u64) -> Option<IndexShape> {
        self.shape.filter(|_| index == INDEX)
    }

    fn embeds(&self, _key: &[u8], value_type: u8, _value: &[u8], out: &mut Vec<u64>) {
        if value_type == DOCUMENT_TYPE && self.shape.is_some() {
            out.push(INDEX);
        }
    }

    fn indexes_of(&self, _key: &[u8], out: &mut Vec<u64>) {
        if self.shape.is_some() {
            out.push(INDEX);
        }
    }
}

/// A stored value whose field gives no text: a version that needs no order.
const PLAIN_TYPE: u8 = 2;

struct Replica {
    disk: MemDisk,
    lsm: Rc<RefCell<Lsm>>,
    sm: RangeSm,
    index: u64,
}

impl Replica {
    fn with(shape: Option<IndexShape>) -> Replica {
        let cfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
        Replica::with_lsm(shape, &cfg)
    }

    /// A replica whose flushes leave their blocks out of the cache: the first read of each waits
    /// for its I/O.
    fn unread() -> Replica {
        let cfg =
            LsmConfig { dir: "core-00/lsm".into(), keep_written: false, ..LsmConfig::default() };
        Replica::with_lsm(Some(IndexShape { definition: DEFINITION, dims: DIMS }), &cfg)
    }

    /// Flushes the LSM to its files, whose blocks the cache then lacks if the LSM keeps none.
    fn flush(&mut self) {
        self.lsm.borrow_mut().flush();
        self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
    }

    fn with_lsm(shape: Option<IndexShape>, cfg: &LsmConfig) -> Replica {
        let mut disk = MemDisk::new();
        let lsm = Rc::new(RefCell::new(Lsm::recover(cfg, &mut disk).unwrap().0));
        let mut sm =
            RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
        sm.set_embed_catalog(Rc::new(Catalog { shape }));
        Replica { disk, lsm, sm, index: 0 }
    }

    fn new() -> Replica {
        Replica::with(Some(IndexShape { definition: DEFINITION, dims: DIMS }))
    }

    fn apply(&mut self, at: Hlc, c: &Command) -> RangeOutput {
        self.index += 1;
        let ctx = ApplyCtx { group: G, index: self.index, term: 1, ts: at };
        self.sm.apply(&c.encode(), &ctx).unwrap()
    }

    /// Writes a version of document `key` at `at`.
    fn write(&mut self, key: &[u8], at: Hlc) {
        self.write_typed(key, DOCUMENT_TYPE, at);
    }

    /// Writes a version of document `key` of `value_type` at `at`.
    fn write_typed(&mut self, key: &[u8], value_type: u8, at: Hlc) {
        let put = Put { key: key.to_vec(), value_type, value: b"text".to_vec() };
        let c = Command::Write {
            puts: vec![put],
            deletes: vec![],
            dedup: None,
            live_delta: 0,
            docs: None,
        };
        assert_eq!(self.apply(at, &c), RangeOutput::Applied { ts: at });
    }

    /// Deletes document `key` at `at`.
    fn delete(&mut self, key: &[u8], at: Hlc) {
        let c = Command::Write {
            puts: vec![],
            deletes: vec![key.to_vec()],
            dedup: None,
            live_delta: 0,
            docs: None,
        };
        assert_eq!(self.apply(at, &c), RangeOutput::Applied { ts: at });
    }

    fn derived(&mut self, at: Hlc, w: &DerivedWrite) -> RangeOutput {
        self.apply(at, &Command::DerivedWrite { body: w.encode() })
    }

    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        let view = self.lsm.borrow().view();
        let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
        for _ in 0..MAX_ROUNDS {
            let found = view.get(&mut self.lsm.borrow_mut(), key, newest);
            match found {
                Lookup::Hit(f) => return Some(f.value.to_vec()),
                Lookup::NotFound => return None,
                Lookup::Failed(e) => panic!("{e}"),
                Lookup::Miss(_) => {
                    self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                }
            }
        }
        panic!("get never finished")
    }
}

fn header(document: &[u8], version: Hlc) -> Header {
    Header {
        index: INDEX,
        definition: DEFINITION,
        document: document.to_vec(),
        version,
        digest: [7; 32],
    }
}

fn passage(ordinal: u32) -> Passage {
    Passage { ordinal, start: 0, end: 4, vector: vec![ordinal as f32, 1.0] }
}

fn vectors(document: &[u8], version: Hlc, ordinals: &[u32], last: bool) -> DerivedWrite {
    DerivedWrite {
        header: header(document, version),
        first: ordinals.first().copied().unwrap_or(0),
        last,
        retired: 0,
        content: Content::Passages(ordinals.iter().map(|o| passage(*o)).collect()),
    }
}

fn below(t: Hlc) -> Hlc {
    match t.logical {
        0 => Hlc { physical: t.physical - 1, logical: u32::MAX },
        l => Hlc { physical: t.physical, logical: l - 1 },
    }
}

#[test]
fn a_committed_version_reaches_the_indexer_with_its_version_also_once_replaced() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01b", ts(20));
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)), "the mark waits for the first version");
    // The order of the version the second one already replaced applies all the same.
    let out = r.derived(ts(30), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(out, RangeOutput::Applied { ts: ts(30) });
    let got = r.sm.take_derived().unwrap();
    assert_eq!(
        got,
        vec![Delivery {
            index: INDEX,
            document: b"\x01b".to_vec(),
            version: ts(10),
            delivered: Delivered::Passages(vec![passage(0)]),
        }]
    );
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(20)));
    let key = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    assert!(r.get(key.as_bytes()).is_some(), "the passage is in the derived space");
    r.derived(ts(31), &vectors(b"\x01b", ts(20), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(31), "nothing lacks its order any more");
}

#[test]
fn a_duplicate_changes_nothing() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0], true));
    r.take_and_forget();
    let again = r.derived(ts(21), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(again, RangeOutput::DerivedDiscarded);
    assert_eq!(r.sm.take_derived().unwrap(), vec![]);
    assert_eq!(r.sm.embed_mark(INDEX), ts(20));
}

#[test]
fn an_order_before_the_one_of_an_earlier_version_applies_and_the_mark_waits() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01c", ts(11));
    let out = r.derived(ts(20), &vectors(b"\x01c", ts(11), &[0], true));
    assert_eq!(out, RangeOutput::Applied { ts: ts(20) });
    assert_eq!(r.sm.take_derived().unwrap().len(), 1);
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)), "the first version still lacks its order");
    r.derived(ts(21), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(21));
}

/// Each failure of a read of derived writes says what failed, for the node's log.
#[test]
fn a_failed_read_of_derived_writes_says_what_failed() {
    use crate::sm::DerivedReadError;
    let lsm =
        DerivedReadError::Lsm(teseladb_lsm::LsmError::Corrupt { file: 3, offset: 4 }).to_string();
    assert!(lsm.starts_with("reading derived writes: "), "{lsm}");
    let stored = DerivedReadError::Stored(vec![1, 0xab]).to_string();
    assert_eq!(stored, "a derived write that no order writes: [1, ab]");
    assert_eq!(DerivedReadError::Unavailable.to_string(), "a block of derived writes did not come");
}

/// A host that reads the vectors back from the derived space takes none from the range: setting it drops the
/// deliveries queued, and no order queues one after; the stored passages hold them.
#[test]
fn a_range_whose_host_reads_back_queues_no_delivery() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01c", ts(11));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0], true));
    r.sm.set_reads_back(false);
    r.sm.set_reads_back(true);
    assert_eq!(r.sm.take_derived().unwrap(), vec![], "the queued delivery is dropped");
    assert_eq!(
        r.derived(ts(21), &vectors(b"\x01c", ts(11), &[0], true)),
        RangeOutput::Applied { ts: ts(21) }
    );
    assert_eq!(r.sm.take_derived().unwrap(), vec![], "none queued");
    let read = r.sm.stored_passages_reading(INDEX, b"\x01c", ts(11), &mut r.disk).unwrap();
    assert_eq!(read, Some(vec![passage(0)]));
}

#[test]
fn the_chunks_of_a_version_deliver_nothing_until_the_last() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0, 1], false));
    assert_eq!(
        r.sm.take_derived().unwrap(),
        vec![],
        "a chunk that is not the last delivers nothing"
    );
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)));
    // The same chunk again is a duplicate.
    let again = r.derived(ts(21), &vectors(b"\x01b", ts(10), &[0, 1], false));
    assert_eq!(again, RangeOutput::DerivedDiscarded);
    r.derived(ts(22), &vectors(b"\x01b", ts(10), &[2], true));
    let got = r.sm.take_derived().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].delivered, Delivered::Passages(vec![passage(0), passage(1), passage(2)]));
    assert_eq!(r.sm.embed_mark(INDEX), ts(22));
}

#[test]
fn a_copy_without_its_origin_is_discarded() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01b", ts(20));
    // The origin has no vectors applied yet.
    let copy = DerivedWrite::copy(header(b"\x01b", ts(20)), ts(10), 0);
    assert_eq!(r.derived(ts(30), &copy), RangeOutput::DerivedDiscarded);
    assert_eq!(r.sm.take_derived().unwrap(), vec![]);
    // Nor does one whose origin is not before its own version.
    let ahead = DerivedWrite::copy(header(b"\x01b", ts(10)), ts(20), 0);
    assert_eq!(r.derived(Hlc { physical: 30, logical: 1 }, &ahead), RangeOutput::DerivedDiscarded);
    // Once the origin has them, the copy applies and hands the origin's version to the indexer.
    r.derived(ts(31), &vectors(b"\x01b", ts(10), &[0], true));
    r.take_and_forget();
    let copy = DerivedWrite::copy(header(b"\x01b", ts(20)), ts(10), 0);
    assert_eq!(r.derived(ts(32), &copy), RangeOutput::Applied { ts: ts(32) });
    let got = r.sm.take_derived().unwrap();
    assert_eq!(got[0].version, ts(20));
    assert_eq!(got[0].delivered, Delivered::Copy(ts(10)));
    assert_eq!(r.sm.embed_mark(INDEX), ts(32));
}

#[test]
fn an_order_of_a_dropped_index_or_of_another_definition_is_discarded() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    let mut other = vectors(b"\x01b", ts(10), &[0], true);
    other.header.definition = DEFINITION + 1;
    assert_eq!(r.derived(ts(20), &other), RangeOutput::DerivedDiscarded);
    let mut unknown = vectors(b"\x01b", ts(10), &[0], true);
    unknown.header.index = INDEX + 1;
    assert_eq!(r.derived(ts(21), &unknown), RangeOutput::DerivedDiscarded);
    assert_eq!(r.sm.take_derived().unwrap(), vec![]);

    let mut dropped = Replica::with(None);
    let out = dropped.derived(ts(20), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(out, RangeOutput::DerivedDiscarded);
}

#[test]
fn a_no_vector_order_keeps_its_reason_and_moves_the_mark() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    let none = DerivedWrite::no_vector(header(b"\x01b", ts(10)), Reason::Rejected, 0);
    assert_eq!(r.derived(ts(20), &none), RangeOutput::Applied { ts: ts(20) });
    let got = r.sm.take_derived().unwrap();
    assert_eq!(got[0].delivered, Delivered::NoVector(Reason::Rejected));
    assert_eq!(r.sm.embed_mark(INDEX), ts(20));
    let key = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    let stored = r.get(key.as_bytes()).expect("the reason is stored");
    assert_eq!(stored.last(), Some(&(Reason::Rejected as u8)));
}

#[test]
fn the_pending_versions_and_the_mark_survive_a_restart() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01c", ts(11));
    r.derived(ts(20), &vectors(b"\x01c", ts(11), &[0], true));
    let Replica { mut disk, lsm, .. } = r;
    lsm.borrow_mut().flush();
    lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
    drop(lsm);
    let cfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg, &mut disk).unwrap().0));
    let mut sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    sm.set_embed_catalog(Rc::new(Catalog { shape }));
    assert_eq!(sm.embed_mark(INDEX), below(ts(10)), "the first version still waits");
    let mut r = Replica { disk, lsm, sm, index: 3 };
    r.derived(ts(21), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(21));
}

#[test]
fn a_split_hands_the_new_range_its_pending_versions_and_its_mark() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01n", ts(11));
    let split = Command::Split {
        at: b"\x01m".to_vec(),
        new_range: GroupId(8),
        records: vec![],
        right_live: 0,
    };
    r.apply(ts(12), &split);
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)), "the left half keeps its own version");
    r.derived(ts(13), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(13), "the version of the right half left with it");
    let right = RangeSm::try_open(GroupId(8), b"\x01m".to_vec(), END.to_vec(), r.lsm.clone());
    let right = right.unwrap().expect("in memory");
    assert_eq!(right.embed_mark(INDEX), below(ts(11)));
    assert_eq!(right.embed_indexes(), vec![INDEX]);
}

impl Replica {
    /// The value of `key` as a read at `at` sees it.
    fn get_at(&mut self, key: &[u8], at: Hlc) -> Option<Vec<u8>> {
        let view = self.lsm.borrow().view();
        for _ in 0..MAX_ROUNDS {
            let found = view.get(&mut self.lsm.borrow_mut(), key, at);
            match found {
                Lookup::Hit(f) => return Some(f.value.to_vec()),
                Lookup::NotFound => return None,
                Lookup::Failed(e) => panic!("{e}"),
                Lookup::Miss(_) => {
                    self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                }
            }
        }
        panic!("get never finished")
    }
}

/// 026 T172 (FR-066): once the mark and the GC threshold pass the version that replaces another,
/// the derived writes of the replaced one go under a range tombstone at that entry's mark, which
/// the compaction that follows drops with them once the threshold passes it.
#[test]
fn the_derived_writes_of_a_replaced_version_retire_once_the_mark_passes_its_successor() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01b", ts(20));
    r.write(b"\x01c", ts(21));
    r.derived(ts(30), &vectors(b"\x01b", ts(10), &[0, 1], true));
    r.derived(ts(31), &vectors(b"\x01c", ts(21), &[0], true));
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 1);
    assert!(r.get(old.as_bytes()).is_some(), "the mark has not passed its successor yet");
    r.derived(ts(32), &vectors(b"\x01b", ts(20), &[0], true));
    assert!(r.get(old.as_bytes()).is_some(), "a read between 10 and 20 may still come");
    r.gc(ts(33), ts(20));
    assert!(r.get(old.as_bytes()).is_none(), "retired for reads at and past the entry");
    assert!(r.get_at(old.as_bytes(), ts(32)).is_some(), "an older read still sees it");
    let new = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(20), 0);
    assert!(r.get(new.as_bytes()).is_some(), "the successor's stay");
    let other = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01c", ts(21), 0);
    assert!(r.get(other.as_bytes()).is_some(), "another document's stay");
}

/// The threshold the host hands the LSM covers the derived writes too, or their range tombstones
/// never drop them (026 FR-066).
#[test]
fn the_gc_threshold_covers_the_derived_writes_of_each_index() {
    use crate::sm::RangeState;
    let mut r = Replica::new();
    assert_eq!(r.sm.embed_gc_intervals(), vec![]);
    r.write(b"\x01b", ts(10));
    let span = teseladb_keys::space::derived_span(INDEX, START, END);
    assert_eq!(r.sm.embed_gc_intervals(), vec![span]);
}

/// Dropping the index retires all of its derived writes: the range hands their span for the
/// compaction to drop whole (026 FR-066).
#[test]
fn a_dropped_index_hands_its_derived_writes_to_go_whole() {
    use crate::sm::RangeState;
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    assert_eq!(r.sm.embed_dropped_spans(), vec![]);
    r.sm.set_embed_catalog(Rc::new(Catalog { shape: None }));
    let span = teseladb_keys::space::derived_span(INDEX, START, END);
    assert_eq!(r.sm.embed_dropped_spans(), vec![span]);
}

#[test]
fn a_successor_applied_first_retires_its_predecessor_when_the_mark_passes_it() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01b", ts(20));
    r.derived(ts(30), &vectors(b"\x01b", ts(20), &[0], true));
    r.derived(ts(31), &vectors(b"\x01b", ts(10), &[0], true));
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    r.gc(ts(32), ts(20));
    assert!(r.get(old.as_bytes()).is_none());
    // The successor waits to retire across a restart.
    let mut s = Replica::new();
    s.write(b"\x01b", ts(10));
    s.write(b"\x01b", ts(20));
    s.derived(ts(30), &vectors(b"\x01b", ts(20), &[0], true));
    let Replica { mut disk, lsm, .. } = s;
    lsm.borrow_mut().flush();
    lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
    let mut sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    sm.set_embed_catalog(Rc::new(Catalog { shape }));
    let mut s = Replica { disk, lsm, sm, index: 3 };
    s.derived(ts(31), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(s.sm.embed_mark(INDEX), ts(31));
    let mut s = reopen(s);
    s.gc(ts(32), ts(20));
    assert!(s.get(old.as_bytes()).is_none());
}

/// Closes `r` and opens its range again from the LSM, as after a restart.
fn reopen(r: Replica) -> Replica {
    let Replica { mut disk, lsm, index, .. } = r;
    lsm.borrow_mut().flush();
    lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
    let mut sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    sm.set_embed_catalog(Rc::new(Catalog { shape }));
    Replica { disk, lsm, sm, index }
}

/// Bytes the passages `ordinals` of `document` at `version` take in the derived space: key and
/// stored value (type, content, start, end and a vector of [`DIMS`] floats).
fn passages_size(document: &[u8], version: Hlc, ordinals: &[u32]) -> u64 {
    let key = |o| teseladb_keys::KeyBuilder::derived(INDEX, document, version, o).as_bytes().len();
    ordinals.iter().map(|o| (key(*o) + 2 + 8 + 4 * DIMS) as u64).sum()
}

/// Bytes the key of a «no vector» order of `document` at `version` takes with its reason.
fn no_vector_size(document: &[u8], version: Hlc) -> u64 {
    let key = teseladb_keys::KeyBuilder::derived(INDEX, document, version, 0);
    (key.as_bytes().len() + 3) as u64
}

/// 026 T172 (FR-066, `derived-writes.md` «Bytes retirados»): an order adds what it stores to the
/// range's live bytes, which `storageBytes` reads; the first order of a version carries the bytes
/// of the version it replaces, the range keeps them with the version in local key `13`, also
/// across a restart, and takes them off once the mark passes the version.
#[test]
fn an_order_counts_what_it_stores_and_the_retired_bytes_leave_once_the_mark_passes() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0, 1], true));
    let first = passages_size(b"\x01b", ts(10), &[0, 1]);
    assert_eq!(r.sm.live_bytes(), first);
    r.write(b"\x01c", ts(15));
    r.write(b"\x01b", ts(20));
    let mut head = vectors(b"\x01b", ts(20), &[0], false);
    head.retired = first;
    r.derived(ts(22), &head);
    let mut r = reopen(r);
    r.derived(ts(23), &vectors(b"\x01b", ts(20), &[1, 2], true));
    let second = passages_size(b"\x01b", ts(20), &[0, 1, 2]);
    assert_eq!(r.sm.live_bytes(), first + second, "the mark has not passed 20: 15 waits");
    r.derived(ts(24), &vectors(b"\x01c", ts(15), &[0], true));
    let other = passages_size(b"\x01c", ts(15), &[0]);
    assert_eq!(r.sm.live_bytes(), first + second + other, "the threshold has not passed 20");
    r.gc(ts(25), ts(20));
    assert_eq!(r.sm.live_bytes(), second + other, "both passed 20: the bytes of 10 left");
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 1);
    assert!(r.get(old.as_bytes()).is_none());
}

/// 026 T172 (FR-066): a deletion waits for its «no vector» order of reason 5, which carries the
/// bytes of the version it replaced; once it applies and the mark passes it, those derived writes
/// retire and their bytes leave the range's live bytes.
#[test]
fn a_deletion_waits_for_its_reason_5_order_and_then_retires_the_version_it_replaced() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0], true));
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    r.delete(b"\x01b", ts(30));
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(30)), "the deletion waits for its order");
    assert!(r.get(old.as_bytes()).is_some());
    let retired = passages_size(b"\x01b", ts(10), &[0]);
    let gone = DerivedWrite::no_vector(header(b"\x01b", ts(30)), Reason::Deleted, retired);
    assert_eq!(r.derived(ts(31), &gone), RangeOutput::Applied { ts: ts(31) });
    r.gc(ts(32), ts(30));
    assert!(r.get(old.as_bytes()).is_none(), "retired once both passed the deletion");
    assert!(r.get_at(old.as_bytes(), ts(30)).is_some(), "an older read still sees it");
    assert_eq!(r.sm.embed_mark(INDEX), ts(31));
    assert_eq!(r.sm.live_bytes(), no_vector_size(b"\x01b", ts(30)));
    let got = r.sm.take_derived().unwrap();
    assert_eq!(got.last().map(|d| d.delivered.clone()), Some(Delivered::NoVector(Reason::Deleted)));
}

/// 026 T172 (FR-066): what the derived writes of a span of the range's documents take, which a
/// tenant that shares the range counts in `storageBytes`: the passages each order stores, and
/// once a deletion's mark passes, only its «no vector» order.
#[test]
fn the_derived_bytes_of_a_span_of_documents_come_and_retire_with_their_orders() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01c", ts(11));
    assert_eq!(r.sm.derived_bytes_in(START, END).unwrap(), Some(0));
    r.derived(ts(12), &vectors(b"\x01b", ts(10), &[0, 1], true));
    r.derived(ts(13), &vectors(b"\x01c", ts(11), &[0], true));
    let (b, c) = (passages_size(b"\x01b", ts(10), &[0, 1]), passages_size(b"\x01c", ts(11), &[0]));
    assert_eq!(r.sm.derived_bytes_in(START, END).unwrap(), Some(b + c));
    assert_eq!(r.sm.derived_bytes_in(b"\x01b", b"\x01c").unwrap(), Some(b), "only b's");
    r.delete(b"\x01b", ts(20));
    let gone = DerivedWrite::no_vector(header(b"\x01b", ts(20)), Reason::Deleted, b);
    r.derived(ts(21), &gone);
    r.gc(ts(22), ts(20));
    let after = no_vector_size(b"\x01b", ts(20)) + c;
    assert_eq!(r.sm.derived_bytes_in(START, END).unwrap(), Some(after));
    assert_eq!(r.sm.live_bytes(), after, "the same figure as the range's live bytes");
}

/// A version without text waits for its reason-5 order too; while the version it replaced waits
/// for its own, the derived writes retire when the mark passes the replacement, also across a
/// restart.
#[test]
fn a_version_without_text_retires_its_predecessor_once_the_mark_passes_it() {
    for restart in [false, true] {
        let mut r = Replica::new();
        r.write(b"\x01b", ts(10));
        r.write_typed(b"\x01b", PLAIN_TYPE, ts(20));
        let retired = passages_size(b"\x01b", ts(10), &[0]);
        let gone = DerivedWrite::no_vector(header(b"\x01b", ts(20)), Reason::Deleted, retired);
        r.derived(ts(30), &gone);
        if restart {
            r = reopen(r);
        }
        assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)), "restart {restart}");
        r.derived(ts(31), &vectors(b"\x01b", ts(10), &[0], true));
        r.gc(ts(32), ts(20));
        let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
        assert!(r.get(old.as_bytes()).is_none(), "restart {restart}: retired");
        assert_eq!(r.sm.embed_mark(INDEX), ts(31));
        assert_eq!(r.sm.live_bytes(), no_vector_size(b"\x01b", ts(20)), "restart {restart}");
    }
}

/// Splits `r` at `\x01m` into range 8 and opens the right half with the same catalog.
fn split_in_two(r: &mut Replica, at: Hlc) -> RangeSm {
    let split =
        Command::Split { at: b"\x01m".to_vec(), new_range: RIGHT, records: vec![], right_live: 0 };
    r.apply(at, &split);
    let right = RangeSm::try_open(RIGHT, b"\x01m".to_vec(), END.to_vec(), r.lsm.clone());
    let mut right = right.unwrap().expect("in memory");
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    right.set_embed_catalog(Rc::new(Catalog { shape }));
    right
}

const RIGHT: GroupId = GroupId(8);

/// 026 T175 (FR-068, FR-070): the versions a transaction commits wait for their derived write at
/// its commit mark, a deletion too, once the range resolves the transaction's intents; an aborted
/// transaction leaves nothing waiting.
#[test]
fn a_committed_transaction_leaves_its_versions_waiting_at_its_commit_mark() {
    use crate::command::{IntentPut, Resolution};
    use crate::intents::{IntentOp, TxnId, TxnStatus, record_key};
    let put = || IntentOp::Put { value_type: DOCUMENT_TYPE, value: b"text".to_vec() };
    for status in [TxnStatus::Committed, TxnStatus::Aborted] {
        let mut r = Replica::new();
        r.write(b"\x01c", ts(5));
        r.derived(ts(6), &vectors(b"\x01c", ts(5), &[0], true));
        let txn = TxnId(0x75);
        let intents = Command::PutIntents {
            txn,
            record_key: record_key(txn),
            intents: vec![
                IntentPut { key: b"\x01b".to_vec(), op: put(), replaces: None },
                IntentPut { key: b"\x01c".to_vec(), op: IntentOp::Delete, replaces: None },
            ],
        };
        r.apply(ts(10), &intents);
        assert_eq!(r.sm.embed_mark(INDEX), ts(10), "an intent waits for nothing");
        let committed = status == TxnStatus::Committed;
        let commit = |op: IntentOp| committed.then_some(op);
        let resolve = Command::ResolveIntents {
            txn,
            status,
            commit_ts: if committed { ts(12) } else { Hlc { physical: 0, logical: 0 } },
            resolutions: vec![
                Resolution { key: b"\x01b".to_vec(), intent_ts: ts(10), commit: commit(put()) },
                Resolution {
                    key: b"\x01c".to_vec(),
                    intent_ts: ts(10),
                    commit: commit(IntentOp::Delete),
                },
            ],
            live_delta: 0,
            docs: None,
        };
        r.apply(ts(14), &resolve);
        if !committed {
            assert_eq!(r.sm.embed_mark(INDEX), ts(14), "an abort leaves nothing waiting");
            continue;
        }
        assert_eq!(r.sm.embed_mark(INDEX), below(ts(12)), "both versions wait at the commit");
        let mut r = reopen(r);
        assert_eq!(r.sm.embed_mark(INDEX), below(ts(12)), "also after a restart");
        r.derived(ts(15), &vectors(b"\x01b", ts(12), &[0], true));
        let retired = passages_size(b"\x01c", ts(5), &[0]);
        let gone = DerivedWrite::no_vector(header(b"\x01c", ts(12)), Reason::Deleted, retired);
        assert_eq!(r.derived(ts(16), &gone), RangeOutput::Applied { ts: ts(16) });
        assert_eq!(r.sm.embed_mark(INDEX), ts(16));
    }
}

/// 026 FR-071: the passages a version's stored derived writes give, which an indexer that lost
/// what it kept in a restart links again: a copy gives those of its origin, a «no vector» order
/// none, and a version still waiting for its order nothing yet; also after a restart.
#[test]
fn the_stored_passages_of_a_version_read_back() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0, 1], true));
    // Document c waits at 15: the mark stays below it and the origin of the copy is kept.
    r.write(b"\x01c", ts(15));
    r.write(b"\x01b", ts(20));
    let copy = DerivedWrite {
        header: header(b"\x01b", ts(20)),
        first: 0,
        last: true,
        retired: 0,
        content: Content::Copy(ts(10)),
    };
    assert_eq!(r.derived(ts(21), &copy), RangeOutput::Applied { ts: ts(21) });
    r.write(b"\x01d", ts(31));
    let none = DerivedWrite::no_vector(header(b"\x01d", ts(31)), Reason::Rejected, 0);
    r.derived(ts(32), &none);
    let mut r = reopen(r);
    let read = |r: &mut Replica, doc: &[u8], at: Hlc| {
        r.sm.stored_passages_reading(INDEX, doc, at, &mut r.disk).unwrap()
    };
    let both = Some(vec![passage(0), passage(1)]);
    assert_eq!(read(&mut r, b"\x01b", ts(10)), both);
    assert_eq!(read(&mut r, b"\x01b", ts(20)), both, "a copy gives its origin's passages");
    assert_eq!(read(&mut r, b"\x01c", ts(15)), None, "still waiting for its order");
    assert_eq!(read(&mut r, b"\x01d", ts(31)), Some(vec![]), "no vector");
    assert_eq!(read(&mut r, b"\x01e", ts(31)), None, "nothing stored and nothing waiting");
    // Once the mark and the threshold pass 20 the copy still gives its origin's passages: a copy
    // inherits them, and they retire with it (`derived-writes.md`).
    r.derived(ts(33), &vectors(b"\x01c", ts(15), &[0], true));
    r.gc(ts(34), ts(20));
    assert_eq!(read(&mut r, b"\x01b", ts(20)), both, "the copy keeps its origin's passages");
    let mut r = reopen(r);
    assert_eq!(read(&mut r, b"\x01b", ts(20)), both, "also after a restart");
}

/// 026 T345 (FR-065, FR-095): the terms a version's stored derived writes give, which the segments
/// of a `search` index read back by version; as passages with vectors they are none.
#[test]
fn the_stored_terms_of_a_version_read_back() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    let terms = |ordinal| TermPassage {
        ordinal,
        start: 0,
        end: 4,
        terms: vec![("7".to_owned(), 1.5), ("8".to_owned(), 0.25)],
    };
    let w = DerivedWrite {
        header: header(b"\x01b", ts(10)),
        first: 0,
        last: true,
        retired: 0,
        content: Content::Terms(vec![terms(0), terms(1)]),
    };
    assert_eq!(r.derived(ts(11), &w), RangeOutput::Applied { ts: ts(11) });
    let read = r.sm.stored_derived(INDEX, b"\x01b", ts(10)).unwrap();
    assert_eq!(read, Some(Some(StoredDerived::Terms(vec![terms(0), terms(1)]))));
    let as_vectors = r.sm.stored_passages(INDEX, b"\x01b", ts(10)).unwrap();
    assert_eq!(as_vectors, Some(Some(vec![])), "terms are no vectors");
    r.write(b"\x01c", ts(15));
    let none = r.sm.stored_derived(INDEX, b"\x01c", ts(15)).unwrap();
    assert_eq!(none, Some(None), "still waiting for its order");
}

/// 026 FR-066 («Bytes retirados»): the leader reads the bytes the stored derived writes of the
/// version before a new one take, which the new version's first order carries; a document whose
/// key starts like another's does not mix with it.
#[test]
fn the_leader_reads_the_bytes_of_the_version_a_new_one_replaces() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01bb", ts(11));
    r.derived(ts(12), &vectors(b"\x01b", ts(10), &[0, 1], true));
    r.derived(ts(13), &vectors(b"\x01bb", ts(11), &[0], true));
    r.write(b"\x01b", ts(20));
    let before = |r: &mut Replica, doc: &[u8], at: Hlc| {
        r.sm.derived_bytes_before_reading(INDEX, doc, at, &mut r.disk).unwrap()
    };
    assert_eq!(before(&mut r, b"\x01b", ts(20)), passages_size(b"\x01b", ts(10), &[0, 1]));
    assert_eq!(before(&mut r, b"\x01b", ts(10)), 0, "nothing before the first version");
    assert_eq!(before(&mut r, b"\x01bb", ts(30)), passages_size(b"\x01bb", ts(11), &[0]));
}

/// Counts the live bytes of `spans` in `r`'s LSM as the leader does before a split.
fn count(r: &mut Replica, spans: Vec<(Vec<u8>, Vec<u8>)>) -> u64 {
    let mut scan = crate::local_keys::LiveScan::over(&r.lsm, spans);
    for _ in 0..MAX_ROUNDS {
        match scan.step(&r.lsm) {
            Some(Ok(bytes)) => return bytes,
            Some(Err(())) => panic!("the count failed"),
            None => {
                r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
            }
        }
    }
    panic!("the count never finished")
}

/// 026 T172 (FR-066): the leader's count before a split takes the right half's derived writes
/// with its data, so each half's `storageBytes` holds the derived writes of its own documents.
#[test]
fn a_split_counts_the_right_halfs_derived_writes_with_it() {
    use crate::sm::RangeState;
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01n", ts(11));
    let data_right = count(&mut r, vec![(b"\x01m".to_vec(), END.to_vec())]);
    r.derived(ts(12), &vectors(b"\x01b", ts(10), &[0], true));
    r.derived(ts(13), &vectors(b"\x01n", ts(11), &[0, 1], true));
    let derived = r.sm.embed_gc_intervals();
    let spans = crate::local_keys::split_count_spans(b"\x01m", END, &derived);
    let right = count(&mut r, spans);
    assert_eq!(right, data_right + passages_size(b"\x01n", ts(11), &[0, 1]));
}

/// The merge of range 8 into `r`, with what the right range froze.
fn merge_of(right: &RangeSm, mark: Hlc) -> Command {
    let absorb = crate::command::Absorbed {
        end: END.to_vec(),
        gc: Hlc { physical: 0, logical: 0 },
        mark,
        live: 0,
        records: vec![],
        fences: vec![],
        archive: crate::archive::Archive::default(),
        embed: right.absorbed_embed(),
    };
    Command::Merge { right: RIGHT, merge: 1, absorb: Some(absorb) }
}

#[test]
fn a_merge_carries_the_right_ranges_halfway_versions_with_their_next_ordinal() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01n", ts(11));
    let mut right = split_in_two(&mut r, ts(12));
    // The right range applies the first chunk of its version and waits for ordinal 2.
    let mut head = vectors(b"\x01n", ts(11), &[0, 1], false);
    head.retired = 33;
    let chunk = Command::DerivedWrite { body: head.encode() };
    let ctx = ApplyCtx { group: RIGHT, index: 1, term: 1, ts: ts(13) };
    assert_eq!(right.apply(&chunk.encode(), &ctx).unwrap(), RangeOutput::Applied { ts: ts(13) });
    r.derived(ts(14), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(14));
    // The version keeps the retired bytes its first chunk brought on its way to the left range.
    let halfway: Vec<u64> = right.absorbed_embed().halfway.iter().map(|h| h.retired).collect();
    assert_eq!(halfway, vec![33]);

    let merge = merge_of(&right, ts(13));
    assert_eq!(merge.kind(), crate::command::KIND_MERGE_DERIVED);
    assert_eq!(merge.format(), crate::command::FORMAT_DERIVED);
    assert_eq!(Command::decode(&merge.encode()), Ok(merge.clone()));
    assert_eq!(r.apply(ts(15), &merge), RangeOutput::Merged { right: RIGHT, merge: 1 });

    assert_eq!(r.sm.embed_mark(INDEX), below(ts(11)), "the right range's version still waits");
    let again = r.derived(ts(16), &vectors(b"\x01n", ts(11), &[0, 1], false));
    assert_eq!(again, RangeOutput::DerivedDiscarded, "its first chunk is already applied");
    let rest = r.derived(ts(17), &vectors(b"\x01n", ts(11), &[2], true));
    assert_eq!(rest, RangeOutput::Applied { ts: ts(17) });
    assert_eq!(r.sm.embed_mark(INDEX), ts(17));
    // The chunk the right range applied reaches the indexer with the last one.
    let got = r.sm.take_derived_reading(&mut r.disk).unwrap();
    let all = Delivered::Passages(vec![passage(0), passage(1), passage(2)]);
    let of_n: Vec<_> =
        got.iter().filter(|d| d.document == b"\x01n").map(|d| &d.delivered).collect();
    assert_eq!(of_n, vec![&all]);
}

/// The chunks of a version applied before a restart reach the indexer with its last chunk: the
/// range reads them back from the derived space.
#[test]
fn the_chunks_applied_before_a_restart_reach_the_indexer_with_the_last() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0, 1], false));
    let Replica { mut disk, lsm, .. } = r;
    lsm.borrow_mut().flush();
    lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
    drop(lsm);
    let cfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg, &mut disk).unwrap().0));
    let mut sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    sm.set_embed_catalog(Rc::new(Catalog { shape }));
    let mut r = Replica { disk, lsm, sm, index: 2 };
    r.derived(ts(21), &vectors(b"\x01b", ts(10), &[2], true));
    let got = r.sm.take_derived_reading(&mut r.disk).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].delivered, Delivered::Passages(vec![passage(0), passage(1), passage(2)]));
    assert_eq!(r.sm.take_derived().unwrap(), vec![], "delivered once");
}

#[test]
fn a_merged_range_keeps_the_halfway_versions_and_the_smaller_mark_after_a_restart() {
    let mut r = Replica::new();
    r.write(b"\x01n", ts(11));
    let right = split_in_two(&mut r, ts(12));
    let merge = merge_of(&right, ts(12));
    r.apply(ts(15), &merge);
    let Replica { mut disk, lsm, .. } = r;
    lsm.borrow_mut().flush();
    lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
    let reopened = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
    assert_eq!(reopened.embed_mark(INDEX), below(ts(11)));
    let interval = crate::local_keys::embed_marks_interval(G);
    let mut stored = Replica { disk, lsm, sm: reopened, index: 3 };
    let view = stored.lsm.borrow().view();
    let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
    let mut cursor = view.scan(&interval.0, &interval.1, newest);
    let mut found = Vec::new();
    loop {
        match cursor.next(&mut stored.lsm.borrow_mut()) {
            teseladb_lsm::Step::Item(i) => found.push(i.value.to_vec()),
            teseladb_lsm::Step::Done => break,
            teseladb_lsm::Step::Failed(e) => panic!("{e}"),
            teseladb_lsm::Step::Miss(_) => {
                stored.lsm.borrow_mut().run_io(&mut stored.disk, Nanos::ZERO);
            }
        }
    }
    // The smaller of the left range's mark (its last mark) and the right range's.
    let marks: Vec<Option<Hlc>> = found.iter().map(|v| crate::sm::decode_hlc(v)).collect();
    assert_eq!(marks, vec![Some(below(ts(11)))]);
}

#[test]
fn a_derived_write_is_a_command_of_format_9() {
    let c = Command::DerivedWrite { body: vectors(b"\x01b", ts(10), &[0], true).encode() };
    assert_eq!(c.kind(), crate::command::KIND_DERIVED_WRITE);
    assert_eq!(crate::command::KIND_DERIVED_WRITE, 30);
    assert_eq!(c.format(), crate::command::FORMAT_DERIVED);
    assert_eq!(crate::command::FORMAT_DERIVED, 9);
    assert_eq!(Command::decode(&c.encode()), Ok(c));
}

impl Replica {
    fn take_and_forget(&mut self) {
        self.sm.take_derived().unwrap();
    }
}
