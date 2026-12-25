//! The scan by columns gives the rows of the scan by rows, whichever of them the ranges have in blocks.

use std::rc::Rc;

use teseladb_keys::rel::row::Kind;
use teseladb_rel_core::columns::{BATCH_ROWS, data_type, value};
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, CHAROID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NAMEOID, OIDOID, TEXTOID,
};
use teseladb_rel_core::relation::{Relation, Storage};
use teseladb_rel_core::services::{Direction, RowScan, ScanSpec};
use teseladb_rel_core::{Datum, Oid, Row};

use super::OrderedScan;
use crate::heap::Reader;
use crate::kv::memory::MemoryKv;
use crate::kv::{KvSource, ReadAt};
use crate::row::{Column, INLINE, RowFormat};
use crate::table::Table;
use crate::testing::Db;

pub(super) const COLUMNS: [(&str, Oid); 10] = [
    ("id", INT4OID),
    ("small", INT2OID),
    ("big", INT8OID),
    ("real", FLOAT4OID),
    ("double", FLOAT8OID),
    ("flag", BOOLOID),
    ("letter", CHAROID),
    ("object", OIDOID),
    ("called", NAMEOID),
    ("body", TEXTOID),
];
const STORAGES: [Storage; 10] = [
    Storage::Int4,
    Storage::Int2,
    Storage::Int8,
    Storage::Float4,
    Storage::Float8,
    Storage::Bool,
    Storage::Char,
    Storage::Oid,
    Storage::Name,
    Storage::Bytes,
];

/// A row whose text is short, long enough to be compressed, or kept apart.
pub(super) fn row(i: i32) -> Vec<Option<Datum>> {
    let body: String = match i % 100 {
        7 => "again ".repeat(1_000),
        // It does not get much smaller.
        9 => (0..2 * INLINE as u64)
            .map(|n| (b'a' + (n * n * 31 % 1_009 % 26) as u8) as char)
            .collect(),
        n => format!("text {n}"),
    };
    let number = (i % 3 != 0).then(|| Datum::from(i64::from(i) << 33));
    vec![
        Some(i.into()),
        Some((i as i16 - 9).into()),
        number,
        Some((i as f32 / 3.0).into()),
        Some((f64::from(i) / 7.0).into()),
        Some((i % 2 == 0).into()),
        Some((b'a' + (i % 26) as u8).into()),
        Some(Oid(4_000_000_000 + i as u32).into()),
        Some(format!("name{i}").into()),
        Some(body.into()),
    ]
}

/// A table whose rows come in blocks of some, with rows changed, deleted and moved.
pub(super) fn table(key: &[&str], block: usize) -> (Db, Oid) {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&COLUMNS, key);
    db.rows(t, (1..=300).map(row).collect());
    db.begin();
    for found in db.all(t) {
        let id = found.row.need(1).unwrap().as_i32().unwrap();
        match id % 40 {
            3 => drop(db.delete(t, &found.id)),
            4 => drop(db.update(t, &found.id, row(id + 1))),
            5 => drop(db.update(t, &found.id, row(id + 1_000))),
            _ => {}
        }
    }
    db.commit();
    let rel = db.rel(t);
    by_columns(&mut db, &rel, block);
    (db, t)
}

pub(super) fn by_columns(db: &mut Db, rel: &Rc<Relation>, block: usize) {
    let (kv, s) = (db.ranges.kv.clone(), &mut db.kit.session);
    let handle: crate::kv::KvHandle = Rc::new(std::cell::RefCell::new(kv.clone()));
    let table = Table::open(s, rel, &handle, crate::kv::ReadAt::default()).unwrap();
    kv.keep_blocks(table.format.kinds().to_vec(), block);
}

/// The rows of a part, and how many each batch had.
fn columns(
    db: &mut Db,
    rel: &Rc<Relation>,
    wanted: &[i16],
    part: (u32, u32),
) -> Option<(Vec<String>, Vec<usize>)> {
    let s = &mut db.kit.session;
    let mut scan = s.store().scan_columns(s, rel, wanted, part).unwrap()?;
    let (mut rows, mut sizes) = (Vec::new(), Vec::new());
    while let Some(batch) = scan.next(s).unwrap() {
        sizes.push(batch.num_rows());
        assert_eq!(batch.num_columns(), wanted.len());
        for (column, wanted) in batch.columns().iter().zip(wanted) {
            if let Some(storage) = STORAGES.get(*wanted as usize - 1) {
                assert_eq!(column.data_type(), &data_type(*storage));
            }
        }
        for row in 0..batch.num_rows() {
            let values = batch.columns().iter().map(|c| value(c, row).unwrap());
            rows.push(format!("{:?}", values.collect::<Vec<_>>()));
        }
    }
    Some((rows, sizes))
}

fn by_rows(db: &mut Db, rel: &Rc<Relation>, wanted: &[i16], part: (u32, u32)) -> Vec<String> {
    let s = &mut db.kit.session;
    let spec = ScanSpec { columns: Some(wanted.to_vec()), ..ScanSpec::default() };
    let mut scan = s.store().scan_part(s, rel, &spec, part).unwrap().unwrap();
    let mut rows = Vec::new();
    while let Some(Row(values)) = scan.next(s, Direction::Forward).unwrap().map(|r| r.row) {
        let values: Vec<_> = wanted.iter().map(|c| values[*c as usize - 1].clone()).collect();
        rows.push(format!("{values:?}"));
    }
    rows
}

#[test]
fn each_part_by_columns_is_the_same_part_by_rows() {
    let all: Vec<i16> = (1..=COLUMNS.len() as i16).collect();
    for key in [&["id"][..], &["called", "id"], &[]] {
        for block in [1, 17, 1_000] {
            let (mut db, t) = table(key, block);
            let rel = db.rel(t);
            for wanted in [&all[..], &[3], &[10, 1], &[1, 9], &[]] {
                for of in [1, 3] {
                    for at in 0..of {
                        let rows = by_rows(&mut db, &rel, wanted, (at, of));
                        let (found, _) = columns(&mut db, &rel, wanted, (at, of)).unwrap();
                        assert_eq!(found, rows, "{key:?} {block} {wanted:?} {at} of {of}");
                    }
                }
            }
        }
    }
}

/// The rows of a scan by rows of a table as it is given, and those by columns.
fn both(db: &mut Db, table: &Rc<Table>) -> [Vec<String>; 2] {
    let ranges = db.ranges.clone();
    let s = &mut db.kit.session;
    let wanted = [1, 11];
    let columns = (1..=11).map(|c| wanted.contains(&c)).collect();
    let (kv, at) = (ranges.kv(s).unwrap(), ranges.at(s).unwrap());
    let reader = Reader { table: table.clone(), kv, at, columns: Some(columns), division: None };
    let mut scan = OrderedScan::new(s, reader.clone(), ScanSpec::default(), None).unwrap();
    let mut rows = Vec::new();
    while let Some(row) = scan.next(s, Direction::Forward).unwrap() {
        rows.push(format!("{:?}", wanted.map(|c| row.row.get(c).cloned())));
    }
    let mut scan = super::columns::open(reader, &wanted, (0, 1)).unwrap().unwrap();
    let mut found = Vec::new();
    while let Some(batch) = scan.next(s).unwrap() {
        for row in 0..batch.num_rows() {
            let values = batch.columns().iter().map(|c| value(c, row).unwrap());
            found.push(format!("{:?}", values.collect::<Vec<_>>()));
        }
    }
    [rows, found]
}

#[test]
fn a_column_that_came_after_has_its_value_in_the_rows_of_before() {
    for block in [1, 50] {
        let (mut db, t) = table(&["id"], block);
        let rel = db.rel(t);
        let handle = db.ranges.clone().kv(&mut db.kit.session).unwrap();
        let s = &mut db.kit.session;
        let old = Table::open(s, &rel, &handle, ReadAt::default()).unwrap();
        let columns = old.format.columns.clone();
        let later = Column { missing: Some(99.into()), ..columns[7].clone() };
        let later = Column { storage: Storage::Int4, kind: Kind::Int4, ..later };
        let format = RowFormat::new([columns, vec![later]].concat());
        let (space, layout) = (old.space, old.layout.clone());
        let mut new = Table::assemble(s, rel, space, layout, Vec::new()).unwrap();
        new.format = format;
        let new = Rc::new(new);
        // The blocks were written before it came, and after.
        for kinds in [old.format.kinds(), new.format.kinds()] {
            db.ranges.kv.keep_blocks(kinds.to_vec(), block);
            let [rows, found] = both(&mut db, &new);
            assert!(rows.len() > 280 && rows.iter().all(|r| r.contains("99")), "{rows:?}");
            assert_eq!(found, rows);
        }
    }
}

#[test]
fn a_batch_has_no_more_rows_than_it_may() {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&[("id", INT4OID)], &["id"]);
    let many = BATCH_ROWS as i32 + 100;
    db.rows(t, (0..many).map(|i| vec![Some(i.into())]).collect());
    let rel = db.rel(t);
    assert!(columns(&mut db, &rel, &[1], (0, 1)).is_none(), "the ranges give rows");
    by_columns(&mut db, &rel, 5_000);
    let (rows, sizes) = columns(&mut db, &rel, &[1], (0, 1)).unwrap();
    assert_eq!((rows.len(), sizes), (many as usize, vec![BATCH_ROWS, 100]));
    assert!(columns(&mut db, &rel, &[1], (2, 2)).is_none(), "no such part");
    assert!(columns(&mut db, &rel, &[-1], (0, 1)).is_none(), "no column of the rows");
}
