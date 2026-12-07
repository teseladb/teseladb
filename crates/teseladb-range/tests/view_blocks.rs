//! The reads of a view over blocks of a file (005 FR-028, 010 FR-033, FR-034, 025 FR-023): a block missing from the
//! cache goes to the caller, who reads it or cannot; a part stops at its share of blocks once it has a document and
//! gives where the scan goes on; a scan that reads too many blocks without a document, or whose block the caller
//! cannot read, goes to the core; a scan of pieces takes the column blocks whole.

mod common;

use std::sync::Arc;

use common::*;
use teseladb_bson::{Document, RawValue};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::Pieces;
use teseladb_keys::zone::Zones;
use teseladb_lsm::ViewCache;
use teseladb_range::push::Piece;
use teseladb_range::view::RangeView;

/// Documents written.
const DOCS: i64 = 300;
/// The tenant whose keys fall in the range's `[START, END)`.
const TENANT: u32 = 0x6100_0000;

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

fn put(c: &mut Cluster, n: NodeId, i: i64) {
    let k = key(i);
    let doc = Document::new().with("n", i).to_bytes().unwrap();
    c.mutate_with(n, &[&k], Box::new(PutDoc(k.clone(), doc)), None);
    c.settle();
}

/// A leader whose documents are flushed into a file of column blocks with their bounds, none of them read yet.
fn written() -> (Cluster, NodeId) {
    let cfg = LsmConfig {
        dir: "core-00/lsm".into(),
        block_bytes: 4096,
        column_pieces: Pieces { bounds: true, ..Pieces::NONE },
        // The flush leaves its blocks out of the cache: the first read of each asks for it.
        keep_written: false,
        ..LsmConfig::default()
    };
    let mut c = Cluster::of(1, cfg, 1024);
    let n = c.elect();
    c.nodes[&n].host.views().ask_closed();
    for i in 0..DOCS {
        put(&mut c, n, i);
    }
    c.nodes.get_mut(&n).unwrap().host.lsm().borrow_mut().flush();
    c.settle();
    c.ticks(20);
    (c, n)
}

fn supply(disk: &mut MemDisk, view: &RangeView, need: &teseladb_lsm::BlockNeed) -> bool {
    let Ok(file) = disk.read_all(std::path::Path::new(&need.path)) else { return false };
    let (from, len) = (need.offset as usize, need.len as usize);
    file.get(from..from + len).is_some_and(|b| view.lsm().supply(need, b).is_ok())
}

fn every(docs: &[&[u8]]) -> u64 {
    u64::MAX >> (64 - docs.len())
}

fn any_block(_: &dyn Zones) -> bool {
    true
}

/// How a test reads the blocks: from the disk, or not at all.
#[derive(Clone, Copy, PartialEq)]
enum Supply {
    Disk,
    Never,
}

/// The documents `scan_matching_at` takes of the whole range with `examine` and `blocks`: `None` when it goes to the
/// core, else how many rows and where it goes on.
fn matching(
    c: &mut Cluster,
    n: NodeId,
    (examine, blocks): (usize, usize),
    how: Supply,
) -> Option<(usize, Option<Vec<u8>>)> {
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    let read = view.scan_matching_at(
        &mut cache,
        (START, END),
        (examine, blocks),
        at,
        || now,
        ReadConcern::Local,
        |need| how == Supply::Disk && supply(disk, &view, need),
        keep,
    )?;
    Some((read.rows.len(), read.next))
}

/// The pieces `scan_pieces_at` takes of the whole range with `examine` and `blocks`, as the columns `want`.
fn pieces(
    c: &mut Cluster,
    n: NodeId,
    (examine, blocks): (usize, usize),
    want: &[&str],
    how: Supply,
) -> Option<teseladb_range::view::Pieces> {
    let now = c.now;
    let view = c.nodes[&n].host.views().get(G).expect("the view of a range this node leads");
    let at = view.closed_mark();
    let disk = &mut c.nodes.get_mut(&n).unwrap().disk;
    let mut cache = ViewCache::default();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    let want: Arc<[String]> = want.iter().map(|w| (*w).to_owned()).collect();
    view.scan_pieces_at(
        &mut cache,
        (START, END),
        (examine, blocks),
        at,
        || now,
        ReadConcern::Local,
        |need| how == Supply::Disk && supply(disk, &view, need),
        keep,
        want,
    )
}

/// Documents a set of pieces stands for.
fn docs_of(p: &teseladb_range::view::Pieces) -> usize {
    p.pieces.iter().map(docs_of_piece).sum()
}

/// Documents a piece stands for.
fn docs_of_piece(p: &Piece) -> usize {
    match p {
        Piece::Row(_) => 1,
        Piece::Columns(c) => c.docs,
        Piece::Passed(p) => p.docs,
    }
}

/// A part reads blocks up to its share once it has a document and gives where it goes on; with every block it takes
/// the whole range. A scan that gets no block it needs, or that may read none, goes to the core.
#[test]
fn a_scan_of_matching_documents_reads_its_share_of_blocks_or_goes_to_the_core() {
    let whole = DOCS as usize;
    let (mut c, n) = written();
    let (rows, next) = matching(&mut c, n, (whole + 1, 1), Supply::Disk).expect("served outside");
    assert!(rows > 0 && rows < whole, "one block's documents: {rows}");
    assert!(next.is_some(), "it goes on after them");
    let all = matching(&mut c, n, (whole + 1, 10_000), Supply::Disk).expect("served outside");
    assert_eq!(all, (whole, None));
    let (mut c, n) = written();
    assert_eq!(matching(&mut c, n, (whole, 0), Supply::Disk), None, "no block to read");
    assert_eq!(matching(&mut c, n, (whole, 64), Supply::Never), None, "a block it cannot read");
}

/// A scan of pieces takes the documents of a column block as its columns, all of them examined, and stops after the
/// piece that reaches the documents it was to examine; the same refusals as the matching scan send it to the core.
#[test]
fn a_scan_of_pieces_takes_column_blocks_whole_and_stops_after_its_documents() {
    let whole = DOCS as usize;
    let (mut c, n) = written();
    let part = pieces(&mut c, n, (whole + 1, 1), &["n"], Supply::Disk).expect("served outside");
    assert!(part.next.is_some() && part.examined < whole, "{}", part.examined);
    let all = pieces(&mut c, n, (whole + 1, 10_000), &["n"], Supply::Disk).expect("served outside");
    let columns = all.pieces.iter().filter(|p| matches!(p, Piece::Columns(_))).count();
    assert!(columns > 0, "column blocks taken whole among {} pieces", all.pieces.len());
    assert_eq!((docs_of(&all), all.examined, all.next), (whole, whole, None));
    let at = all.pieces.iter().position(|p| matches!(p, Piece::Columns(_))).unwrap();
    let examine = all.pieces[..=at].iter().map(docs_of_piece).sum::<usize>();
    let first = pieces(&mut c, n, (examine, 10_000), &["n"], Supply::Disk).expect("served outside");
    let Some(Piece::Columns(block)) = first.pieces.last() else { panic!("a column block last") };
    assert_eq!(first.next, Some([block.last.as_slice(), &[0]].concat()));
    assert_eq!(first.examined, examine);
    let (mut c, n) = written();
    assert!(pieces(&mut c, n, (whole, 0), &["n"], Supply::Disk).is_none(), "no block to read");
    assert!(
        pieces(&mut c, n, (whole, 64), &["n"], Supply::Never).is_none(),
        "a block it cannot read"
    );
}

/// The bounds of a field from blocks the caller cannot read are none: the caller scans.
#[test]
fn the_bounds_from_blocks_the_caller_cannot_read_are_none() {
    let (c, n) = written();
    let view = c.nodes[&n].host.views().get(G).expect("the view");
    let at = view.closed_mark();
    let mut cache = ViewCache::default();
    let now = c.now;
    assert_eq!(view.bounds_at(&mut cache, (START, END), "n", at, || now, |_| false), None);
}
