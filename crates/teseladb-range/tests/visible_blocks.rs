//! The documents a SQL statement sees locally in a range with windows released to the cold tier, from its column
//! blocks (025 T240, `RangeView::visible_at`): the local documents without those whose rule field is a date of a
//! window the read takes from its files. The count and the bounds equal those of the documents a scan at the same
//! mark reads less the hidden ones, after a release, a rewrite of a hidden document, a delete and a flush; and none
//! (the caller scans) where a block mixes hidden and seen documents and a field's bounds are asked.

mod common;

use common::*;
use teseladb_bson::{Document, RawValue, Value};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::{Bounds, Pieces};
use teseladb_lsm::ViewCache;
use teseladb_range::view::{HiddenWindow, Part, RangeView, Unseen, Visible};

/// Documents written.
const DOCS: i64 = 300;
/// The tenant whose keys fall in the range's `[START, END)`.
const TENANT: u32 = 0x6100_0000;
/// The date of document 0; document `i` is `i` milliseconds earlier.
const LATEST: i64 = 1_700_000_000_000;

/// Writes one stored document at its key, or deletes the key.
struct Write(Vec<u8>, Option<Vec<u8>>);

impl Mutation for Write {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let (puts, deletes) = match &self.1 {
            Some(doc) => {
                (vec![Put { key: self.0.clone(), value_type: 1, value: doc.clone() }], vec![])
            }
            None => (vec![], vec![self.0.clone()]),
        };
        Ok(Outcome { puts, deletes, change: vec![], result: vec![] })
    }
}

fn key(i: i64) -> Vec<u8> {
    KeyBuilder::document(TENANT, 7, RawValue::Int64(i)).as_bytes().to_vec()
}

fn doc(i: i64, when: i64) -> Vec<u8> {
    Document::new().with("n", i - 100).with("when", Value::DateTime(when)).to_bytes().unwrap()
}

fn write(c: &mut Cluster, n: NodeId, i: i64, doc: Option<Vec<u8>>) {
    let k = key(i);
    c.mutate_with(n, &[&k], Box::new(Write(k.clone(), doc)), None);
    c.settle();
}

/// A leader whose documents `0..DOCS` (document `i` dated `LATEST - i`) are flushed into a file of column blocks,
/// with their bounds when `bounds`.
fn written(bounds: bool) -> (Cluster, NodeId) {
    let cfg = LsmConfig {
        dir: "core-00/lsm".into(),
        block_bytes: 4096,
        column_pieces: Pieces { bounds, ..Pieces::NONE },
        ..LsmConfig::default()
    };
    let mut c = Cluster::of(1, cfg, 1024);
    let n = c.elect();
    c.nodes[&n].host.views().ask_closed();
    for i in 0..DOCS {
        write(&mut c, n, i, Some(doc(i, LATEST - i)));
    }
    flushed(&mut c, n);
    (c, n)
}

fn flushed(c: &mut Cluster, n: NodeId) {
    c.nodes.get_mut(&n).unwrap().host.lsm().borrow_mut().flush();
    c.settle();
    c.ticks(20);
}

fn supply(disk: &mut MemDisk, view: &RangeView, need: &teseladb_lsm::BlockNeed) -> bool {
    let Ok(file) = disk.read_all(std::path::Path::new(&need.path)) else { return false };
    let (from, len) = (need.offset as usize, need.len as usize);
    file.get(from..from + len).is_some_and(|b| view.lsm().supply(need, b).is_ok())
}

/// The window of the documents dated `[low, high)` over the whole range.
fn window(low: i64, high: i64) -> HiddenWindow {
    HiddenWindow { span: (START.to_vec(), END.to_vec()), low, high }
}

fn at_closed(c: &Cluster, n: NodeId) -> Hlc {
    c.nodes[&n].host.views().get(G).expect("the view").closed_mark()
}

/// What the blocks give.
fn from_blocks(
    c: &mut Cluster,
    n: NodeId,
    hidden: &[HiddenWindow],
    field: Option<&str>,
) -> Option<Visible> {
    let at = at_closed(c, n);
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    view.visible_at(
        &mut cache,
        (START, END),
        ("when", hidden),
        field,
        at,
        || now,
        |need| supply(disk, &view, need),
    )
}

/// The oracle: the documents a scan at the same mark reads whose date is in no window, and the bounds of `n`.
fn from_scan(c: &mut Cluster, n: NodeId, hidden: &[HiddenWindow]) -> (u64, Bounds) {
    let at = at_closed(c, n);
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    let part = Part { docs: 10_000, backward: false, blocks: 10_000 };
    let read = view
        .scan_at_pausing(
            &mut cache,
            (START, END),
            part,
            at,
            || now,
            ReadConcern::Local,
            |need| supply(disk, &view, need),
            || {},
        )
        .expect("served by the view");
    assert_eq!(read.next, None, "read whole");
    let (mut docs, mut bounds) = (0, Bounds::default());
    for (key, (_, stored)) in &read.rows {
        let d = teseladb_keys::stored::raw(stored).expect("a stored document");
        let when = match d.get("when") {
            Some(RawValue::DateTime(w)) => Some(w),
            _ => None,
        };
        let gone =
            when.is_some_and(|w| hidden.iter().any(|h| h.holds(key) && h.low <= w && w < h.high));
        if !gone {
            docs += 1;
            if let Some(v) = d.get("n") {
                bounds.add(&v);
            }
        }
    }
    (docs, bounds)
}

#[test]
fn the_documents_seen_locally_from_the_blocks_are_those_a_scan_sees_without_the_released_ones() {
    for bounds in [false, true] {
        let (mut c, n) = written(bounds);
        // Nothing released: every document, and the bounds of every block.
        let none = from_blocks(&mut c, n, &[], Some("n"));
        let (docs, all) = from_scan(&mut c, n, &[]);
        if bounds {
            let none = none.expect("every block keeps its bounds");
            assert_eq!((none.docs, none.bounds), (docs, Some(all)));
        }
        // Documents 0..=99 released: their dates are the window's.
        let hidden = [window(LATEST - 99, LATEST + 1)];
        let (docs, seen_bounds) = from_scan(&mut c, n, &hidden);
        assert_eq!(docs, (DOCS - 100) as u64);
        let count = from_blocks(&mut c, n, &hidden, None).expect("a count from the blocks");
        assert_eq!(count.docs, docs, "with bounds kept: {bounds}");
        // The bounds of `n`: a block holding hidden and seen documents sends them to the scan.
        if let Some(v) = from_blocks(&mut c, n, &hidden, Some("n")) {
            assert_eq!((v.docs, v.bounds), (docs, Some(seen_bounds)));
        }

        // A hidden document written again with a date of now, a seen one deleted, then flushed again.
        write(&mut c, n, 5, Some(doc(5, LATEST + 10_000)));
        write(&mut c, n, 200, None);
        for step in 0..2 {
            let (docs, _) = from_scan(&mut c, n, &hidden);
            assert_eq!(docs, (DOCS - 100) as u64, "one more seen, one less: step {step}");
            let count = from_blocks(&mut c, n, &hidden, None).expect("a count from the blocks");
            assert_eq!(count.docs, docs, "step {step}, with bounds kept: {bounds}");
            flushed(&mut c, n);
        }
    }
}

#[test]
fn a_window_that_reaches_a_block_in_part_or_a_mark_past_the_closed_one_sends_the_read_to_the_scan()
{
    let (mut c, n) = written(true);
    // A window over part of the range's keys: the blocks it cuts are read.
    let cut =
        HiddenWindow { span: (START.to_vec(), key(150)), low: LATEST - 299, high: LATEST + 1 };
    if let Some(v) = from_blocks(&mut c, n, std::slice::from_ref(&cut), None) {
        assert_eq!(v.docs, from_scan(&mut c, n, std::slice::from_ref(&cut)).0);
    }
    // Past the closed mark: none.
    let at = at_closed(&c, n);
    let mut past = at;
    past.logical += 1;
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view");
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    let hidden = [window(LATEST - 99, LATEST + 1)];
    let got = view.visible_at(
        &mut cache,
        (START, END),
        ("when", &hidden),
        None,
        past,
        || now,
        |need| supply(disk, &view, need),
    );
    assert!(got.is_none());
}

/// A document outside the blocks counts by its own key and date: a window that does not hold its key hides nothing of
/// it, a date past the window hides nothing either, and a document without the field asked adds no bound.
#[test]
fn a_document_in_memory_counts_by_its_own_key_date_and_field() {
    let (mut c, n) = written(true);
    write(&mut c, n, DOCS, Some(doc(DOCS, LATEST)));
    let bare = Document::new().with("when", Value::DateTime(LATEST + 5)).to_bytes().unwrap();
    write(&mut c, n, DOCS + 1, Some(bare));
    c.ticks(20);
    let hidden =
        [HiddenWindow { span: (key(DOCS + 1), END.to_vec()), low: LATEST - 10, high: LATEST + 1 }];
    let (docs, bounds) = from_scan(&mut c, n, &hidden);
    assert_eq!(docs, (DOCS + 2) as u64);
    let seen = from_blocks(&mut c, n, &hidden, Some("n")).expect("the blocks with their bounds");
    assert_eq!((seen.docs, seen.bounds), (docs, Some(bounds)));
}

#[test]
fn the_view_says_why_it_cannot_give_the_documents_seen_locally() {
    let (mut c, n) = written(true);
    let hidden = [window(LATEST - 99, LATEST + 1)];
    let (docs, _) = from_scan(&mut c, n, &hidden);
    let at = at_closed(&c, n);
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view");
    let ask = ("when", hidden.as_slice());
    // A block the cache lacks and nothing can read (a node whose disks are in memory has no files for this thread
    // to read): unsupplied, and the caller reads the span.
    let got = view.visible_at_why(
        &mut ViewCache::default(),
        (START, END),
        ask,
        None,
        at,
        || now,
        |_| false,
    );
    match got {
        Ok(seen) => assert_eq!(seen.docs, docs, "every block in the cache"),
        Err(why) => assert_eq!(why, Unseen::Unsupplied),
    }
    // Past the closed mark.
    let mut past = at;
    past.logical += 1;
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let got = view.visible_at_why(
        &mut ViewCache::default(),
        (START, END),
        ask,
        None,
        past,
        || now,
        |need| supply(disk, &view, need),
    );
    assert_eq!(got.err(), Some(Unseen::AboveClosed));
    // Every reason has its own name.
    let names: std::collections::BTreeSet<&str> = Unseen::ALL.iter().map(|w| w.name()).collect();
    assert_eq!(names.len(), Unseen::ALL.len());
}
