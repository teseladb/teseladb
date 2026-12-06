//! Range snapshots (005 T020, FR-012): a range of about 64 MB is exported on one replica (its
//! local keys and its data), travels in chunks of at most 1 MiB, is ingested on another with the
//! snapshot's index, and that replica restores the snapshot, reads the same and keeps applying.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Completions, Lookup, Lsm, LsmConfig};
use teseladb_multiraft::{ApplyCtx, StateMachine};
use teseladb_raftlog::{Disk, FileId, MemDisk};
use teseladb_range::command::{Command, DedupRecord, IntentPut, Put};
use teseladb_range::doc_count::{Change, DOCUMENT_VALUE};
use teseladb_range::intents::{IntentOp, TxnId, record_key};
use teseladb_range::sm::{RangeSm, dedup_key, parse_record_value};
use teseladb_range::snapshot::{Assembler, CHUNK_BYTES, Chunk, SnapshotError, split, write_ops};
use teseladb_types::{GroupId, Nanos, Rng};

const G: GroupId = GroupId(7);
const START: &[u8] = b"\x01a";
const END: &[u8] = b"\x01z";
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };
const DOCS: u64 = 32_768;
const MAX_ROUNDS: usize = 1000;

fn ts(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn cfg() -> LsmConfig {
    LsmConfig {
        dir: "core-00/lsm".into(),
        memtable_bytes: 8 << 20,
        target_file_bytes: 8 << 20,
        l1_bytes: 32 << 20,
        cache_bytes: 16 << 20,
        compaction_bytes_per_sec: 1 << 40,
        ..LsmConfig::default()
    }
}

struct Replica {
    disk: MemDisk,
    lsm: Rc<RefCell<Lsm>>,
    sm: RangeSm,
}

impl Replica {
    fn new() -> Replica {
        let mut disk = MemDisk::new();
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
        let sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
        Replica { disk, lsm, sm }
    }

    fn run_io(&mut self) -> Completions {
        self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO)
    }

    fn write(&mut self, index: u64, doc: &[u8], value: Vec<u8>, dedup: Option<DedupRecord>) {
        let put = Put { key: doc.to_vec(), value_type: 1, value };
        let c =
            Command::Write { puts: vec![put], deletes: vec![], dedup, live_delta: 0, docs: None };
        let ctx = ApplyCtx { group: G, index, term: 1, ts: ts(index) };
        self.sm.apply(&c.encode(), &ctx).unwrap();
    }

    fn get(&mut self, key: &[u8], at: Hlc) -> Option<Vec<u8>> {
        let view = self.lsm.borrow().view();
        for _ in 0..MAX_ROUNDS {
            let found = view.get(&mut self.lsm.borrow_mut(), key, at);
            match found {
                Lookup::Hit(f) => return Some(f.value.to_vec()),
                Lookup::NotFound => return None,
                Lookup::Failed(e) => panic!("{e}"),
                Lookup::Miss(_) => {
                    self.run_io();
                }
            }
        }
        panic!("get never finished")
    }
}

fn doc(i: u64) -> Vec<u8> {
    format!("\x01doc{i:06}").into_bytes()
}

#[test]
fn a_64_mb_range_travels_in_chunks_and_the_replica_catches_up() {
    let mut a = Replica::new();
    let mut rng = Rng::new(20);
    for i in 1..=DOCS {
        // Random values: the files keep about 64 MB after compression.
        let mut value = vec![0u8; 2048];
        rng.fill(&mut value);
        let dedup = (i % 1000 == 0).then(|| DedupRecord {
            lsid: u128::from(i),
            txn_number: 1,
            stmt_id: 0,
            result: b"n=1".to_vec(),
            reaching: false,
        });
        a.write(i, &doc(i), value, dedup);
        if i % 4096 == 0 {
            a.run_io();
        }
    }
    a.run_io();
    let snap = a.sm.snapshot();
    let index = a.sm.applied_index();

    // The leader exports its local keys and its data at its current state.
    let mut bytes = Vec::new();
    for (start, end) in a.sm.intervals() {
        let id = a.lsm.borrow_mut().export(&start, &end, NEWEST, "export".into());
        let done = a.run_io();
        let (got, files) = done.exported.into_iter().next().expect("the export finished");
        assert_eq!(got, id);
        for f in files {
            bytes.push(a.disk.read_all(&f.path).unwrap());
        }
    }
    let total: usize = bytes.iter().map(Vec::len).sum();
    assert!(total >= 64 << 20, "{total} bytes");

    // Over the wire, in chunks of at most 1 MiB.
    let chunks = split(G, index, &bytes);
    assert!(chunks.len() >= 64 && chunks.iter().all(|c| c.data.len() <= CHUNK_BYTES));
    let mut asm = Assembler::new(G, index);
    let mut whole = None;
    for c in chunks {
        assert!(whole.is_none(), "complete before the last chunk");
        whole = asm.add(Chunk::decode(&c.encode()).unwrap()).unwrap();
    }
    let whole = whole.expect("every chunk arrived");
    assert_eq!(whole, bytes);

    // The replica writes the files, ingests them and restores the snapshot.
    let mut b = Replica::new();
    assert!(!b.sm.has_data_for(&snap), "it has no data yet");
    let (ops, files) = write_ops(&whole, Path::new("incoming"), FileId(5000));
    for op in ops {
        b.disk.execute(op);
    }
    let intervals = b.sm.intervals();
    let id = b.lsm.borrow_mut().ingest_range(files, intervals, (G, index));
    assert_eq!(b.run_io().ingested, vec![(id, Ok(()))]);
    assert!(b.sm.has_data_for(&snap));
    b.sm.restore(&snap).unwrap();
    assert_eq!(b.sm.applied_index(), index);
    assert_eq!((b.sm.last_mark(), b.sm.gc_threshold()), (a.sm.last_mark(), a.sm.gc_threshold()));
    for i in (1..=DOCS).step_by(509) {
        assert_eq!(b.get(&doc(i), NEWEST), a.get(&doc(i), NEWEST), "doc {i}");
        assert_eq!(b.get(&doc(i), ts(i - 1)), None, "doc {i} before its write");
    }
    let key = dedup_key(G, 1000, 1, 0);
    let record = b.get(&key, NEWEST).expect("the idempotence table travels");
    assert_eq!(parse_record_value(&record).map(|(_, r)| r), Some(&b"n=1"[..]));

    // It keeps applying from the next entry, as the leader does.
    let mut value = vec![7u8; 100];
    value[0] = 1;
    a.write(index + 1, &doc(1), value.clone(), None);
    b.write(index + 1, &doc(1), value, None);
    assert_eq!(b.get(&doc(1), NEWEST), a.get(&doc(1), NEWEST));
    assert_eq!(b.sm.applied_index(), index + 1);
}

/// A tenant whose documents fall inside `[START, END)`.
const TENANT: u32 = 0x6100_0000;

fn doc_key(pk: &[u8]) -> Vec<u8> {
    teseladb_keys::space::KeyBuilder::document_of_pk(TENANT, 4, pk).as_bytes().to_vec()
}

/// A write of one more document of collection `(TENANT, 4)` that says so, and 10 live bytes.
fn counted(pk: &[u8]) -> Command {
    Command::Write {
        puts: vec![Put { key: doc_key(pk), value_type: DOCUMENT_VALUE, value: vec![9] }],
        deletes: vec![],
        dedup: None,
        live_delta: 10,
        docs: Some(vec![((TENANT, 4), Change::docs(1))]),
    }
}

/// An intent of a transaction on a document.
fn intent(pk: &[u8]) -> Command {
    let txn = TxnId(41);
    let op = IntentOp::Put { value_type: DOCUMENT_VALUE, value: vec![7] };
    let intents = vec![IntentPut { key: doc_key(pk), op, replaces: None }];
    Command::PutIntents { txn, record_key: record_key(txn), intents }
}

fn apply(sm: &mut RangeSm, index: u64, c: &Command) {
    let ctx = ApplyCtx { group: G, index, term: 1, ts: ts(index) };
    sm.apply(&c.encode(), &ctx).unwrap();
}

/// The range's local keys and data on `from`, exported at the newest versions as the replicas
/// serve a snapshot's data, ingested on `to` with `index` as its flushed index.
fn ship(from: &mut Replica, to: &mut Replica, index: u64) {
    let mut bytes = Vec::new();
    for (start, end) in from.sm.intervals() {
        from.lsm.borrow_mut().export(&start, &end, NEWEST, "export".into());
        let (_, files) = from.run_io().exported.into_iter().next().expect("exported");
        for f in files {
            bytes.push(from.disk.read_all(&f.path).unwrap());
        }
    }
    let (ops, files) = write_ops(&bytes, Path::new("incoming"), FileId(5000));
    for op in ops {
        to.disk.execute(op);
    }
    // The intervals the data covers, the derived writes' among them, which a replica that holds
    // none yet does not know.
    let intervals = from.sm.intervals();
    let id = to.lsm.borrow_mut().ingest_range(files, intervals, (G, index));
    assert_eq!(to.run_io().ingested, vec![(id, Ok(()))]);
}

/// One search index of level 2 over every document (026 FR-065).
struct OneIndex;

impl teseladb_range::sm::EmbedCatalog for OneIndex {
    fn shape(&self, index: u64) -> Option<teseladb_range::sm::IndexShape> {
        (index == 1).then_some(teseladb_range::sm::IndexShape { definition: 0, dims: 2 })
    }

    fn embeds(&self, key: &[u8], _: u8, _: &[u8], out: &mut Vec<u64>) {
        self.indexes_of(key, out);
    }

    fn indexes_of(&self, key: &[u8], out: &mut Vec<u64>) {
        if key.starts_with(&[1]) {
            out.push(1);
        }
    }
}

/// A replica restored from a snapshot waits for the derived writes of the versions the snapshot's
/// data waits for, as the replica that served it does, and not for those it waited for before
/// (026 FR-068, FR-069): its embedding mark is the served one's. Seed 2 of the simulator's `embed`
/// (`default` plan) restored a replica that kept its own list and passed a version without its
/// derived write.
#[test]
fn a_restored_replica_waits_for_the_derived_writes_its_snapshot_waits_for() {
    let mut a = Replica::new();
    let mut b = Replica::new();
    for r in [&mut a, &mut b] {
        r.sm.set_embed_catalog(Rc::new(OneIndex));
    }
    apply(&mut a.sm, 1, &counted(b"a"));
    apply(&mut a.sm, 2, &counted(b"b"));
    let (snap, index) = (a.sm.snapshot(), a.sm.applied_index());
    assert_eq!(a.sm.embed_pending(1, 8).len(), 2);
    ship(&mut a, &mut b, index);
    let mut restored = b.sm.restore(&snap);
    for _ in 0..MAX_ROUNDS {
        if restored.is_ok() {
            break;
        }
        b.run_io();
        restored = b.sm.restore(&snap);
    }
    restored.unwrap();
    assert_eq!(b.sm.embed_pending(1, 8), a.sm.embed_pending(1, 8));
    assert_eq!(b.sm.embed_mark(1), a.sm.embed_mark(1));
}

/// The derived write of `pk`'s version at `index` for index 1, one passage.
fn derived_of(pk: &[u8], version: u64) -> Command {
    use teseladb_embed::derived::{Content, DerivedWrite, Header, Passage};
    let header = Header {
        index: 1,
        definition: 0,
        document: doc_key(pk),
        version: ts(version),
        digest: [1; 32],
    };
    let passage = Passage { ordinal: 0, start: 0, end: 1, vector: vec![1.0, 0.0] };
    let w = DerivedWrite {
        header,
        first: 0,
        last: true,
        retired: 0,
        content: Content::Passages(vec![passage]),
    };
    Command::DerivedWrite { body: w.encode() }
}

/// A snapshot's data comes from a replica that may have applied entries past its index: there
/// the derived write of a version the snapshot still waits for already applied. The replica that
/// restores it takes the versions waiting at the snapshot's index from the snapshot, at once and
/// with no block to read, and the derived write the log replays applies there as it did on the
/// serving replica. Seeds 10 and 2 of the simulator's `embed`: the restored replica read the
/// newer local keys, discarded the replayed order as a duplicate and passed versions without
/// their derived writes; and a restore that met a block not in memory stopped the group, which
/// restarted the node, whose own snapshot met the same cold block again (seeds 6 and 12).
#[test]
fn a_restored_replica_replays_the_derived_writes_past_its_snapshot_from_the_snapshots_list() {
    let mut a = Replica::new();
    let mut b = Replica::new();
    for r in [&mut a, &mut b] {
        r.sm.set_embed_catalog(Rc::new(OneIndex));
    }
    apply(&mut a.sm, 1, &counted(b"a"));
    apply(&mut a.sm, 2, &counted(b"b"));
    let (snap, index) = (a.sm.snapshot(), a.sm.applied_index());
    apply(&mut a.sm, 3, &derived_of(b"a", 1));
    assert_eq!(a.sm.embed_pending(1, 8).len(), 1);
    ship(&mut a, &mut b, index);
    b.sm.restore(&snap).expect("restored at once");
    assert_eq!(b.sm.embed_pending(1, 8).len(), 2, "the snapshot's index waits for both");
    apply(&mut b.sm, 3, &derived_of(b"a", 1));
    assert_eq!(b.sm.embed_pending(1, 8), a.sm.embed_pending(1, 8));
    assert_eq!(b.sm.embed_mark(1), a.sm.embed_mark(1));
}

/// The replica that serves a snapshot's data exports it at the newest versions: when it has
/// applied entries past the snapshot's index, the replica that ingests it holds their versions,
/// the range's local keys among them, with the snapshot's index as its flushed index. Restarted
/// before it applies those entries, it opens with the local keys they wrote and the log replays
/// them: their documents, intents and live bytes are already counted, and count once (007
/// FR-039; seed 45 of the simulator's `indexes` met such data ahead of its replica).
#[test]
fn a_replica_restarted_over_data_past_its_snapshot_counts_the_replayed_entries_once() {
    let mut a = Replica::new();
    let mut b = Replica::new();
    for r in [&a, &b] {
        r.lsm.borrow_mut().set_newer_range_state(true);
        r.lsm.borrow_mut().set_snapshot_counts(true);
    }
    let entries = [counted(b"a"), counted(b"b"), counted(b"c"), intent(b"d")];
    apply(&mut a.sm, 1, &entries[0]);
    apply(&mut a.sm, 2, &entries[1]);
    let (snap, index) = (a.sm.snapshot(), a.sm.applied_index());
    apply(&mut a.sm, 3, &entries[2]);
    apply(&mut a.sm, 4, &entries[3]);
    assert!(a.sm.counts().exact());
    assert_eq!(a.sm.counts().docs.get(&(TENANT, 4)), Some(&3));
    ship(&mut a, &mut b, index);
    b.sm.restore(&snap).unwrap();
    assert_eq!(b.sm.counts().docs.get(&(TENANT, 4)), Some(&2), "the snapshot's counts");
    // Restarted before it applies entries 3 and 4, then the log replays them.
    let lsm = b.lsm.clone();
    b.sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm, &mut b.disk).unwrap();
    assert_eq!(b.sm.applied_index(), index);
    apply(&mut b.sm, 3, &entries[2]);
    apply(&mut b.sm, 4, &entries[3]);
    assert_eq!(b.sm.counts(), a.sm.counts());
    assert_eq!(b.sm.unresolved_intents(), Some(1));
    assert_eq!(b.sm.live_bytes(), a.sm.live_bytes());
    // The entries after them count as on every replica.
    let next = counted(b"e");
    apply(&mut a.sm, 5, &next);
    apply(&mut b.sm, 5, &next);
    assert_eq!(b.sm.counts(), a.sm.counts());
    assert_eq!(b.sm.live_bytes(), a.sm.live_bytes());
}

/// The range's local keys and data on `from`, exported as the replicas serve a snapshot's data
/// (007 FR-039): each interval's export reports the last entry its files hold, both the same,
/// and `to` ingests them with that entry as its flushed index, never one below the snapshot's
/// `index`. Returns that entry.
fn ship_stated(from: &mut Replica, to: &mut Replica, index: u64) -> u64 {
    let ids: Vec<u64> = from
        .sm
        .intervals()
        .iter()
        .map(|(s, e)| {
            from.lsm.borrow_mut().export_for(G, (s.as_slice(), e.as_slice()), NEWEST, "out".into())
        })
        .collect();
    let done = from.run_io();
    let reached: Vec<u64> = ids
        .iter()
        .map(|id| done.exported_flushed.iter().find(|(e, _)| e == id).expect("started").1)
        .collect();
    assert!(reached.windows(2).all(|w| w[0] == w[1]), "one cut: {reached:?}");
    let mut bytes = Vec::new();
    for id in &ids {
        let files = &done.exported.iter().find(|(e, _)| e == id).expect("exported").1;
        for f in files {
            bytes.push(from.disk.read_all(&f.path).unwrap());
        }
    }
    let (ops, files) = write_ops(&bytes, Path::new("incoming"), FileId(5000));
    for op in ops {
        to.disk.execute(op);
    }
    let stated = reached[0].max(index);
    let intervals = to.sm.intervals();
    let id = to.lsm.borrow_mut().ingest_range(files, intervals, (G, stated));
    assert_eq!(to.run_io().ingested, vec![(id, Ok(()))]);
    stated
}

/// What `read` gives once the blocks it needs are in memory (`None` while one is read).
fn settled<T>(r: &mut Replica, read: impl Fn(&RangeSm) -> Option<T>) -> Option<T> {
    for _ in 0..MAX_ROUNDS {
        if let Some(v) = read(&r.sm) {
            return Some(v);
        }
        r.run_io();
    }
    None
}

/// What a replica derives from its entries, as a replica that has applied the same ones has it.
fn same_state(b: &mut Replica, a: &mut Replica, keys: &[Vec<u8>]) {
    assert_eq!(b.sm.applied_index(), a.sm.applied_index());
    assert_eq!(b.sm.counts(), a.sm.counts());
    assert_eq!(b.sm.unresolved_intents(), a.sm.unresolved_intents());
    assert_eq!(b.sm.live_bytes(), a.sm.live_bytes());
    assert_eq!(b.sm.last_mark(), a.sm.last_mark());
    assert_eq!(settled(b, RangeSm::stored_mark), settled(a, RangeSm::stored_mark));
    assert_eq!(settled(b, RangeSm::stored_counts), settled(a, RangeSm::stored_counts));
    for k in keys {
        for at in [ts(1), ts(2), ts(3), ts(4), ts(5), NEWEST] {
            assert_eq!(b.get(k, at), a.get(k, at), "{k:?} at {at:?}");
        }
    }
}

/// The replica that serves a snapshot's data states the last entry its export holds, past the
/// snapshot's index when it has applied more, and the replica that waits ingests the data with
/// that entry as the range's flushed index (007 FR-039): data and index agree. Restored, it
/// applies the entries in between from the snapshot's state without writing their versions
/// again; restarted before them, it opens at the entry its data reaches and skips them. Either
/// way its counts, intents, live bytes, last mark and versions are the leader's, then and after
/// a restart.
#[test]
fn a_snapshots_data_past_its_index_is_ingested_at_the_entry_it_reaches() {
    for restart in [false, true] {
        let mut a = Replica::new();
        let mut b = Replica::new();
        for r in [&a, &b] {
            r.lsm.borrow_mut().set_newer_range_state(true);
            r.lsm.borrow_mut().set_snapshot_counts(true);
        }
        let entries = [counted(b"a"), counted(b"b"), counted(b"c"), intent(b"d"), counted(b"e")];
        let keys: Vec<Vec<u8>> =
            [b"a", b"b", b"c", b"d", b"e"].iter().map(|k| doc_key(*k)).collect();
        apply(&mut a.sm, 1, &entries[0]);
        apply(&mut a.sm, 2, &entries[1]);
        let (snap, index) = (a.sm.snapshot(), a.sm.applied_index());
        apply(&mut a.sm, 3, &entries[2]);
        apply(&mut a.sm, 4, &entries[3]);
        let stated = ship_stated(&mut a, &mut b, index);
        assert_eq!((index, stated), (2, 4), "the data reaches entry 4");
        assert_eq!(b.lsm.borrow().flushed_index(G), 4);
        b.sm.restore(&snap).unwrap();
        assert_eq!(b.sm.applied_index(), index);
        if restart {
            let lsm = b.lsm.clone();
            b.sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm, &mut b.disk).unwrap();
            // It opens at the entry its data reaches, with that entry's state.
            same_state(&mut b, &mut a, &keys);
        }
        apply(&mut b.sm, 3, &entries[2]);
        apply(&mut b.sm, 4, &entries[3]);
        same_state(&mut b, &mut a, &keys);
        apply(&mut a.sm, 5, &entries[4]);
        apply(&mut b.sm, 5, &entries[4]);
        same_state(&mut b, &mut a, &keys);
        // Restarted, both open with the same state.
        for r in [&mut a, &mut b] {
            r.run_io();
            r.lsm.borrow_mut().flush();
            r.run_io();
            let lsm = r.lsm.clone();
            r.sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm, &mut r.disk).unwrap();
        }
        same_state(&mut b, &mut a, &keys);
        assert_eq!(b.sm.counts().docs.get(&(TENANT, 4)), Some(&4), "restart {restart}");
    }
}

#[test]
fn chunks_out_of_order_or_of_another_snapshot_are_refused() {
    let files = vec![vec![1u8; CHUNK_BYTES + 10], vec![2u8; 5], vec![]];
    let chunks = split(G, 9, &files);
    assert_eq!(chunks.len(), 4, "two chunks, one and an empty file");
    // Another snapshot's chunk.
    let mut asm = Assembler::new(G, 8);
    assert_eq!(asm.add(chunks[0].clone()), Err(SnapshotError::Other));
    assert_eq!(Assembler::new(GroupId(1), 9).add(chunks[0].clone()), Err(SnapshotError::Other));
    // A gap.
    let mut asm = Assembler::new(G, 9);
    assert_eq!(asm.add(chunks[1].clone()), Err(SnapshotError::Gap));
    assert_eq!(asm.add(chunks[2].clone()), Err(SnapshotError::Gap), "not the first file");
    // The same file announced with another size.
    let mut asm = Assembler::new(G, 9);
    asm.add(chunks[0].clone()).unwrap();
    let resized = Chunk { size: 7, ..chunks[1].clone() };
    assert_eq!(asm.add(resized), Err(SnapshotError::Gap));
    // The same chunk twice.
    let mut asm = Assembler::new(G, 9);
    asm.add(chunks[0].clone()).unwrap();
    assert_eq!(asm.add(chunks[0].clone()), Err(SnapshotError::Gap));
    // A file skipped after a whole one.
    let mut asm = Assembler::new(G, 9);
    asm.add(chunks[0].clone()).unwrap();
    asm.add(chunks[1].clone()).unwrap();
    assert_eq!(asm.add(chunks[3].clone()), Err(SnapshotError::Gap));
    // In order, again after a gap: the sender starts over.
    let mut asm = Assembler::new(G, 9);
    assert_eq!(asm.add(chunks[0].clone()), Ok(None));
    assert_eq!(asm.add(chunks[2].clone()), Err(SnapshotError::Gap));
    let mut asm = Assembler::new(G, 9);
    let mut got = None;
    for c in &chunks {
        got = asm.add(c.clone()).unwrap();
    }
    assert_eq!(got, Some(files));
    // A chunk that does not decode.
    let b = chunks[0].encode();
    for cut in [0, 10, 40, b.len() - 1] {
        assert!(Chunk::decode(&b[..cut]).is_err(), "cut at {cut}");
    }
    // No files at all: one empty chunk says so.
    let none = split(G, 3, &[]);
    assert_eq!(Assembler::new(G, 3).add(none[0].clone()), Ok(Some(vec![])));
}

#[test]
fn a_chunk_announcing_an_impossible_size_is_refused_without_reserving_it() {
    // Audit A005-12: the size comes from the network.
    use teseladb_range::snapshot::MAX_FILE_BYTES;
    let huge = Chunk {
        range: G,
        index: 9,
        file: 0,
        files: 1,
        offset: 0,
        size: u64::MAX,
        data: vec![1, 2, 3],
    };
    assert_eq!(Assembler::new(G, 9).add(huge.clone()), Err(SnapshotError::TooLarge));
    let above = Chunk { size: MAX_FILE_BYTES + 1, ..huge.clone() };
    assert_eq!(Assembler::new(G, 9).add(above), Err(SnapshotError::TooLarge));
    // A chunk that would take its file past the size it announced.
    let over = Chunk { size: 2, ..huge };
    assert_eq!(Assembler::new(G, 9).add(over), Err(SnapshotError::Gap));
}

/// The segment files of the search indexes travel with the SST files and come out apart from
/// them (011 FR-013).
#[test]
fn segment_files_travel_with_the_sst_files() {
    use teseladb_range::snapshot::{Bundle, bundle, trailer, unbundle};
    let big = vec![9u8; CHUNK_BYTES + 17];
    let b = Bundle {
        ssts: vec![vec![1, 2, 3], Vec::new(), big.clone()],
        segments: vec![big, vec![4], Vec::new()],
        index: None,
    };
    let mut asm = Assembler::new(G, 4);
    let mut whole = None;
    for c in split(G, 4, &bundle(&b)) {
        whole = asm.add(Chunk::decode(&c.encode()).unwrap()).unwrap();
    }
    let whole = whole.expect("every chunk arrived");
    assert_eq!(whole.last(), Some(&trailer(3, 3)));
    assert_eq!(unbundle(whole), Some(b));
    let empty = Bundle::default();
    assert_eq!(unbundle(bundle(&empty)), Some(empty));
    // Files that are not a bundle are refused.
    assert_eq!(unbundle(Vec::new()), None);
    assert_eq!(unbundle(vec![vec![1, 2, 3]]), None);
    let mut short = bundle(&Bundle { ssts: vec![vec![1]], segments: vec![], index: None });
    short.remove(0);
    assert_eq!(unbundle(short), None);
    let mut cut = bundle(&Bundle::default());
    cut[0].pop();
    assert_eq!(unbundle(cut), None);
}

/// The last file of a bundle states the last entry its SST files hold when the replica that
/// waits asked for it (007 FR-039); without it, it is the file a node of 0.2.2 sends and reads.
#[test]
fn a_bundle_states_the_entry_its_files_reach_only_when_asked() {
    use teseladb_range::snapshot::{Bundle, bundle, trailer, trailer_at, unbundle};
    assert_eq!(trailer_at(2, 1, None), trailer(2, 1));
    assert_eq!(trailer(2, 1).len(), 16, "the 0.2.2 layout");
    let stated = Bundle { ssts: vec![vec![1], vec![2]], segments: vec![vec![3]], index: Some(41) };
    let files = bundle(&stated);
    assert_eq!(files.last(), Some(&trailer_at(2, 1, Some(41))));
    assert_eq!(unbundle(files), Some(stated));
    // A last file with a cut index, or more bytes after it, is no bundle.
    for bad in
        [trailer_at(0, 0, Some(7))[..20].to_vec(), [trailer_at(0, 0, Some(7)), vec![0]].concat()]
    {
        assert_eq!(unbundle(vec![bad]), None);
    }
}
