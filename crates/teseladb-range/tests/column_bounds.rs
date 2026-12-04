//! The bounds of a field in a range at a SQL statement's mark from the bounds its column blocks
//! keep (025, the original's `AggregateStatistics` for `min` and `max`): the same as those of the
//! documents a scan at that mark reads, with the documents outside the blocks the scan takes whole
//! counted by their values; and none (the caller scans) when a block taken whole keeps no bounds or
//! the mark is past what the view closed.

mod common;

use common::*;
use teseladb_bson::{Document, RawValue};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::{Bounds, Pieces};
use teseladb_lsm::ViewCache;
use teseladb_range::view::{Part, RangeView};

/// Documents written.
const DOCS: i64 = 300;
/// The tenant whose keys fall in the range's `[START, END)`.
const TENANT: u32 = 0x6100_0000;
/// The fields of the documents, and one none of them holds.
const FIELDS: [&str; 5] = ["n", "x", "s", "when", "absent"];

/// Writes one stored document at its key.
struct PutDoc(Vec<u8>, Vec<u8>);

impl Mutation for PutDoc {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        Ok(Outcome {
            puts: vec![Put { key: self.0.clone(), value_type: 1, value: self.1.clone() }],
            deletes: vec![],
            change: vec![],
            result: vec![],
        })
    }
}

fn key(i: i64) -> Vec<u8> {
    KeyBuilder::document(TENANT, 7, RawValue::Int64(i)).as_bytes().to_vec()
}

fn doc(i: i64) -> Vec<u8> {
    let mut d = Document::new().with("n", i - 100).with("x", (i % 7) as f64 / -3.0);
    if i % 3 == 0 {
        d.push("s", format!("v{:03}", (i * 37) % 300));
    }
    d.push("when", teseladb_bson::Value::DateTime(1_700_000_000_000 - i));
    d.to_bytes().unwrap()
}

fn put(c: &mut Cluster, n: NodeId, i: i64) {
    let k = key(i);
    c.mutate_with(n, &[&k], Box::new(PutDoc(k.clone(), doc(i))), None);
    c.settle();
}

/// A leader whose documents are flushed into a file of column blocks, with their bounds when
/// `bounds`.
fn written(bounds: bool) -> (Cluster, NodeId) {
    written_with(Pieces { bounds, ..Pieces::NONE })
}

/// A leader whose documents are flushed into a file whose column blocks use `pieces`.
fn written_with(pieces: Pieces) -> (Cluster, NodeId) {
    let cfg = LsmConfig {
        dir: "core-00/lsm".into(),
        block_bytes: 4096,
        column_pieces: pieces,
        ..LsmConfig::default()
    };
    let mut c = Cluster::of(1, cfg, 1024);
    let n = c.elect();
    // A statement reads this view: the leader closes the idle range at the clock (025 FR-023).
    c.nodes[&n].host.views().ask_closed();
    for i in 0..DOCS {
        put(&mut c, n, i);
    }
    let node = c.nodes.get_mut(&n).unwrap();
    node.host.lsm().borrow_mut().flush();
    c.settle();
    // The leader publishes a view of the flushed file.
    c.ticks(20);
    (c, n)
}

fn supply(disk: &mut MemDisk, view: &RangeView, need: &teseladb_lsm::BlockNeed) -> bool {
    let Ok(file) = disk.read_all(std::path::Path::new(&need.path)) else { return false };
    let (from, len) = (need.offset as usize, need.len as usize);
    file.get(from..from + len).is_some_and(|b| view.lsm().supply(need, b).is_ok())
}

/// The bounds of `field` in the whole range at `at`, from the blocks.
fn from_blocks(c: &mut Cluster, n: NodeId, field: &str, at: Hlc) -> Option<Bounds> {
    from_blocks_in(c, n, field, at, (START, END))
}

/// The bounds of `field` in `span` at `at`, from the blocks.
fn from_blocks_in(
    c: &mut Cluster,
    n: NodeId,
    field: &str,
    at: Hlc,
    span: (&[u8], &[u8]),
) -> Option<Bounds> {
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    view.bounds_at(&mut cache, span, field, at, || now, |need| supply(disk, &view, need))
}

/// The oracle: the bounds of `field` among the documents a scan of the range at `at` reads.
fn from_scan(c: &mut Cluster, n: NodeId, field: &str, at: Hlc) -> Bounds {
    from_scan_in(c, n, field, at, (START, END))
}

/// The oracle: the bounds of `field` among the documents a scan of `span` at `at` reads.
fn from_scan_in(c: &mut Cluster, n: NodeId, field: &str, at: Hlc, span: (&[u8], &[u8])) -> Bounds {
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    let part = Part { docs: 10_000, backward: false, blocks: 10_000 };
    let read = view
        .scan_at_pausing(
            &mut cache,
            span,
            part,
            at,
            || now,
            ReadConcern::Local,
            |need| supply(disk, &view, need),
            || {},
        )
        .expect("served by the view");
    assert_eq!(read.next, None, "read whole");
    let mut out = Bounds::default();
    for (_, (_, stored)) in &read.rows {
        let doc = teseladb_keys::stored::raw(stored).expect("a stored document");
        if let Some(v) = doc.get(field) {
            out.add(&v);
        }
    }
    out
}

#[test]
fn the_bounds_of_a_range_from_its_blocks_are_those_of_the_documents_a_scan_reads() {
    let (mut c, n) = written(true);
    let view = c.nodes[&n].host.views().get(G).expect("the view");
    let marks = [view.applied_mark(), view.closed_mark()];
    for at in marks {
        for field in FIELDS {
            let blocks = from_blocks(&mut c, n, field, at);
            assert_eq!(blocks, Some(from_scan(&mut c, n, field, at)), "{field} at {at:?}");
        }
    }
    let n_bounds = from_blocks(&mut c, n, "n", marks[0]).unwrap();
    assert_eq!(n_bounds.ints, Some((-100, DOCS - 101)));
    assert_eq!(from_blocks(&mut c, n, "absent", marks[0]), Some(Bounds::default()));
}

/// In a file with runs (010 FR-033) a span that starts and ends inside a run takes some of its
/// data blocks. The run keeps the bounds of all its documents, so those of the blocks taken come
/// from their values, and the span is still answered from the blocks.
#[test]
fn the_bounds_of_some_blocks_of_a_run_are_those_of_their_documents() {
    let (mut c, n) = written_with(Pieces { bounds: true, runs: true, ..Pieces::NONE });
    let only_bounds = Pieces { bounds: true, ..Pieces::NONE };
    let with_runs = c.nodes[&n].host.lsm().borrow().files_with_column_pieces_beyond(only_bounds);
    assert_eq!(with_runs, 1, "the file of the flush keeps its column blocks in a run");
    let view = c.nodes[&n].host.views().get(G).expect("the view");
    let at = view.applied_mark();
    let mut keys: Vec<Vec<u8>> = (0..DOCS).map(key).collect();
    keys.sort();
    let inside = (keys[60].as_slice(), keys[240].as_slice());
    for field in FIELDS {
        let blocks = from_blocks_in(&mut c, n, field, at, inside);
        assert_eq!(blocks, Some(from_scan_in(&mut c, n, field, at, inside)), "{field} inside");
        // The whole range takes the run whole, and its bounds answer.
        let blocks = from_blocks(&mut c, n, field, at);
        assert_eq!(blocks, Some(from_scan(&mut c, n, field, at)), "{field}");
    }
}

#[test]
fn a_document_outside_the_blocks_or_blocks_without_bounds_send_the_bounds_to_the_scan() {
    // Blocks written without the bounds: the scan reads them.
    let (mut c, n) = written(false);
    let at = c.nodes[&n].host.views().get(G).expect("the view").closed_mark();
    assert_eq!(from_blocks(&mut c, n, "n", at), None);
    // A document written after the flush is in the memtable: outside the blocks, it counts by its
    // value, as the scan reads it.
    let (mut c, n) = written(true);
    put(&mut c, n, DOCS + 5);
    c.ticks(20);
    let at = c.nodes[&n].host.views().get(G).expect("the view").closed_mark();
    let scanned = from_scan(&mut c, n, "n", at);
    assert_eq!(scanned.ints, Some((-100, DOCS - 95)));
    assert_eq!(from_blocks(&mut c, n, "n", at), Some(scanned));
    // A mark above the view's closed mark: writes may be in flight.
    let (mut c, n) = written(true);
    let at = c.nodes[&n].host.views().get(G).expect("the view").closed_mark();
    let mut past_closed = at;
    past_closed.logical += 1;
    assert!(from_blocks(&mut c, n, "n", at).is_some());
    assert_eq!(from_blocks(&mut c, n, "n", past_closed), None);
}
