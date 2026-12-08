//! The readers of a statement's tables (025 FR-030): a backend's read of a part of a span ([`BackendRead`],
//! [`read_with`]) gives the documents its filter keeps and those it passed, as the snapshot read before the statement
//! does, and stops at the documents it may examine; the node's counters of its scans only grow.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_range::read::ReadConcern;
use teseladb_wire::commands::sql::scan::{
    self, BackendRead, Part, ReadAsk, Snapshot, SqlPiece, TableRead,
};

const DB: &str = "t";

fn node(n: i32) -> Mem {
    let mut m = Mem::new();
    let docs: Vec<Value> =
        (1..=n).map(|i| Value::from(Document::new().with("_id", i).with("a", i * 10))).collect();
    let r = m.run(DB, Document::new().with("insert", "c").with("documents", docs));
    assert_eq!(r.get("n"), Some(&Value::Int32(n)), "{r:?}");
    m
}

const LO: [u8; 1] = [teseladb_keys::space::DATA];
const HI: [u8; 1] = [teseladb_keys::space::DATA + 1];

fn ask(examine: usize) -> ReadAsk<'static> {
    ReadAsk { span: (&LO, &HI), examine, concern: ReadConcern::Local, want: None, sent: None }
}

/// The pieces of `part` as (kept, key).
fn pieces(part: &Part) -> Vec<(bool, Vec<u8>)> {
    part.pieces
        .iter()
        .map(|p| match p {
            SqlPiece::Row { key, .. } => (true, key.clone()),
            SqlPiece::Passed { last } => (false, last.clone()),
            SqlPiece::Columns { .. } => panic!("no column blocks in this backend"),
        })
        .collect()
}

#[test]
fn a_backend_read_keeps_what_the_filter_keeps_like_the_snapshot() {
    let mut m = node(3);
    let any = |_: &dyn teseladb_keys::zone::Zones| true;
    // Keeps the second document of each batch.
    let mut keep = |docs: &[&[u8]]| if docs.len() > 1 { 0b010 } else { 0 };
    let read = scan::read_with(&mut m, ask(100), &mut keep, &any).unwrap();
    assert_eq!(read.examined, 3);
    assert_eq!(read.next, None, "the span ends here");
    let mut snapshot = Snapshot::default();
    snapshot.read_from(&mut m, &[(LO.to_vec(), HI.to_vec())], ReadConcern::Local).unwrap();
    let mut keep_all = |docs: &[&[u8]]| (1u64 << docs.len()) - 1;
    let all = snapshot.read(ask(100), &mut keep_all, &any).unwrap();
    assert_eq!(all.examined, 3);
    let keys: Vec<Vec<u8>> = pieces(&all).into_iter().map(|(_, k)| k).collect();
    let kept: Vec<Vec<u8>> =
        pieces(&read).into_iter().filter(|(kept, _)| *kept).map(|(_, k)| k).collect();
    assert_eq!(kept, [keys[1].clone()], "only the second document");
    // The same read through the boxed reader the node hands a statement.
    let mut boxed: Box<dyn TableRead> = Box::new(BackendRead(m));
    let again = boxed.read(ask(100), &mut keep, &any).unwrap();
    assert_eq!(pieces(&again), pieces(&read));
}

#[test]
fn a_read_stops_at_the_documents_it_may_examine_and_says_where_to_go_on() {
    let mut m = node(5);
    let any = |_: &dyn teseladb_keys::zone::Zones| true;
    let mut keep_all = |docs: &[&[u8]]| (1u64 << docs.len()) - 1;
    let mut snapshot = Snapshot::default();
    snapshot.read_from(&mut m, &[(LO.to_vec(), HI.to_vec())], ReadConcern::Local).unwrap();
    let first = snapshot.read(ask(2), &mut keep_all, &any).unwrap();
    assert_eq!(first.examined, 2);
    let last = pieces(&first).last().unwrap().1.clone();
    assert_eq!(first.next, Some([last.as_slice(), &[0]].concat()));
    // A read that examines nothing still takes one document.
    let one = snapshot.read(ask(0), &mut keep_all, &any).unwrap();
    assert_eq!(one.examined, 1);
}

#[test]
fn the_counters_of_the_node_s_scans_only_grow() {
    let before = [
        scan::blocks_pruned_total(),
        scan::column_blocks_total(),
        scan::row_blocks_total(),
        scan::documents_decoded_total(),
        scan::schema_mismatches_total(),
        scan::blocks_checked_total(),
        scan::blocks_zone_unknown_total(),
        scan::blocks_field_absent_total(),
    ];
    let mut m = node(3);
    let r = m.run(DB, doc(&[("sql", Value::from("SELECT a FROM c WHERE a > 10"))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let after = [
        scan::blocks_pruned_total(),
        scan::column_blocks_total(),
        scan::row_blocks_total(),
        scan::documents_decoded_total(),
        scan::schema_mismatches_total(),
        scan::blocks_checked_total(),
        scan::blocks_zone_unknown_total(),
        scan::blocks_field_absent_total(),
    ];
    assert!(after.iter().zip(before).all(|(a, b)| *a >= b), "{before:?} {after:?}");
    assert_eq!(scan::schema_mismatches_by_table().get(&(DB.to_owned(), "c".to_owned())), None);
}
