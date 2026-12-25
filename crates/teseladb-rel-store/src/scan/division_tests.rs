use std::rc::Rc;

use teseladb_keys::rel::order::{VALUE, put_int};
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::services::{Direction, ScanSpec};
use teseladb_rel_core::{Datum, Relation, Store};
use teseladb_rel_testkit::fuzz;

use super::*;
use crate::kv::KvPart;
use crate::kv::memory::MemoryKv;
use crate::testing::Db;

/// The key of a table of the tests, in the middle of its rows.
fn cut(whole: &Span, at: u8) -> Vec<u8> {
    let mut key = [&whole.start[..], &[VALUE]].concat();
    put_int(i64::from(at), &mut key);
    key
}

/// A table of 200 rows, whose key is their number.
fn table() -> (Db, MemoryKv, Rc<Relation>, Span) {
    let kv = MemoryKv::new();
    let mut db = Db::new(&kv);
    let t = db.table(&[("id", INT4OID), ("name", TEXTOID)], &["id"]);
    let rel = db.rel(t);
    db.begin();
    for id in 0..200 {
        db.insert(t, vec![Some(id.into()), Some(Datum::text("x"))]);
    }
    db.next();
    let store = crate::RelStore::of(&mut db.kit.session).unwrap();
    let reader = store.reader(&mut db.kit.session, &rel, None).unwrap();
    let whole = Span::prefix(reader.table.row_key(&[]));
    (db, kv, rel, whole)
}

/// Three ranges: two of a node and one of another.
fn ranges(whole: &Span, leaders: [Option<u64>; 3]) -> Vec<KvPart> {
    let (a, b) = (cut(whole, 50), cut(whole, 120));
    let ends = [(whole.start.clone(), a.clone()), (a, b.clone()), (b, whole.end.clone())];
    let part =
        |((start, end), leader)| KvPart { start, end, leader, here: leader == Some(1), pieces: 4 };
    ends.into_iter().zip(leaders).map(part).collect()
}

/// The numbers each session reads.
fn read(db: &mut Db, store: &Rc<dyn Store>, rel: &Rc<Relation>, of: u32) -> Vec<Vec<i32>> {
    let s = &mut db.kit.session;
    let mut one = |at| {
        let mut scan = store.scan_part(s, rel, &ScanSpec::default(), (at, of)).unwrap().unwrap();
        let mut found = Vec::new();
        while let Some(row) = scan.next(s, Direction::Forward).unwrap() {
            found.push(row.row.0[0].as_ref().unwrap().as_i32().unwrap());
        }
        found
    };
    (0..of).map(&mut one).collect()
}

#[test]
fn each_session_reads_what_its_node_leads() {
    let (mut db, kv, rel, whole) = table();
    kv.set_parts(ranges(&whole, [Some(1), Some(2), Some(1)]));
    let store = db.kit.session.store();
    let said = store.divide(&mut db.kit.session, &rel, &[Some(1), Some(2)]).unwrap().unwrap();
    let divided = store.divided(&rel, &said).unwrap();
    let found = read(&mut db, &divided, &rel, 2);
    assert_eq!(found[0], (0..50).chain(120..200).collect::<Vec<_>>());
    assert_eq!(found[1], (50..120).collect::<Vec<_>>());
    // The ranges are others now: whose each key is does not change.
    kv.set_parts(ranges(&whole, [Some(2), Some(1), Some(2)]));
    assert_eq!(read(&mut db, &divided, &rel, 2), found);
    // For another number of sessions it says nothing, and they all still read each row once.
    let mut all = read(&mut db, &divided, &rel, 3).concat();
    all.sort_unstable();
    assert_eq!(all, (0..200).collect::<Vec<_>>());
}

#[test]
fn the_sessions_of_a_node_share_its_ranges_and_nobody_is_left_out() {
    let (mut db, kv, rel, whole) = table();
    let store = db.kit.session.store();
    // The second and the third are in the same node, and nobody is in that of the last range.
    kv.set_parts(ranges(&whole, [Some(1), Some(2), Some(9)]));
    let nodes = [Some(1), Some(2), Some(2)];
    let said = store.divide(&mut db.kit.session, &rel, &nodes).unwrap().unwrap();
    let divided = store.divided(&rel, &said).unwrap();
    let found = read(&mut db, &divided, &rel, 3);
    assert!(found.iter().all(|rows| !rows.is_empty()), "{found:?}");
    let mut all = found.concat();
    all.sort_unstable();
    assert_eq!(all, (0..200).collect::<Vec<_>>());
}

#[test]
fn the_session_that_asks_reads_what_its_own_node_leads() {
    let (mut db, kv, rel, whole) = table();
    let store = db.kit.session.store();
    kv.set_parts(ranges(&whole, [Some(1), Some(1), Some(2)]));
    // The first one is in the node of the session that asks, which does not say its number.
    let said = store.divide(&mut db.kit.session, &rel, &[None, Some(2)]).unwrap().unwrap();
    let divided = store.divided(&rel, &said).unwrap();
    let found = read(&mut db, &divided, &rel, 2);
    assert_eq!(found[0], (0..120).collect::<Vec<_>>());
    assert_eq!(found[1], (120..200).collect::<Vec<_>>());
}

#[test]
fn what_is_of_one_alone_is_not_divided() {
    let (mut db, kv, rel, whole) = table();
    let store = db.kit.session.store();
    let s = &mut db.kit.session;
    // Nobody knows where it is.
    assert_eq!(store.divide(s, &rel, &[Some(1), Some(2)]).unwrap(), None);
    kv.set_parts(ranges(&whole, [Some(1); 3]));
    assert_eq!(store.divide(s, &rel, &[Some(1), Some(2)]).unwrap(), None);
    assert_eq!(store.divide(s, &rel, &[]).unwrap(), None);
}

fn sample() -> Division {
    let slices = vec![(b"kd".to_vec(), 1), (b"km".to_vec(), 0), (b"l".to_vec(), 1)];
    Division { of: 2, whole: Span { start: b"k".to_vec(), end: b"l".to_vec() }, slices }
}

#[test]
fn a_division_is_read_as_it_was_written() {
    let division = sample();
    let bytes = division.encode();
    assert_eq!(Division::decode(&bytes), Some(division.clone()));
    let bad = [
        Division { of: 1, ..division.clone() },
        Division { slices: division.slices[..2].to_vec(), ..division.clone() },
        Division { slices: division.slices.iter().rev().cloned().collect(), ..division },
    ];
    assert!(bad.iter().all(|d| Division::decode(&d.encode()).is_none()));
    assert_eq!(Division::decode(&[]), None);
}

#[test]
fn what_is_not_of_the_rows_is_not_of_the_division() {
    let division = sample();
    let span = |start: &[u8], end: &[u8]| Span { start: start.to_vec(), end: end.to_vec() };
    assert_eq!(division.part(&[span(b"j", b"k")], (0, 2)), None);
    assert_eq!(division.part(&[span(b"ka", b"kz")], (0, 3)), None);
    assert_eq!(division.part(&[span(b"ka", b"kz")], (0, 2)), Some(vec![span(b"kd", b"km")]));
    let other = Some(vec![span(b"ka", b"kd"), span(b"km", b"kz")]);
    assert_eq!(division.part(&[span(b"ka", b"kz")], (1, 2)), other);
}

#[test]
fn damaged_bytes_are_not_a_division_or_are_a_whole_one() {
    let bytes = String::from_utf8(sample().encode()).unwrap();
    fuzz::run(&[&bytes], 20_000, |input| {
        if let Some(read) = Division::decode(input) {
            assert_eq!(Division::decode(&read.encode()), Some(read.clone()));
            // Whose each slice is, nobody else has it.
            let whole = [read.whole.clone()];
            let of = read.of.min(8);
            let parts: Vec<Span> =
                (0..of).filter_map(|i| read.part(&whole, (i, read.of))).flatten().collect();
            let mut sorted = parts.clone();
            sorted.sort_by(|a, b| a.start.cmp(&b.start));
            assert!(sorted.windows(2).all(|w| w[0].end <= w[1].start));
        }
    });
}
