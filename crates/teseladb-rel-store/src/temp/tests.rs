use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::services::{
    RowLock, ScanSpec, StoredRow, TempFile, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Datum, Oid, Row, states};

use super::disk::{BLOCK, MemoryDisk};
use crate::heap::VERSION_LEN;
use crate::kv::Span;
use crate::kv::memory::MemoryKv;
use crate::table::space_of;
use crate::testing::{Db, backward, by};
use crate::{RelStore, is_new_table, size};

fn row(key: i32, value: &str) -> Vec<Option<Datum>> {
    vec![Some(key.into()), Some(value.into())]
}

/// A table with a primary key and an index of its second column.
fn table(db: &mut Db, name: &str, temporary: bool) -> (Oid, Oid) {
    let table = db.kit.table(name, &[("a", INT4OID), ("b", TEXTOID)], &["a"]);
    if temporary {
        let changes = [(pg_class::RELPERSISTENCE, Datum::from(pg_class::RELPERSISTENCE_TEMP))];
        db.change(pg_class::RELATION_RELATION_ID, table, &changes);
    }
    let own = db.rel(table).indexes.clone();
    db.begin();
    own.into_iter().for_each(|i| db.build(table, i).unwrap());
    db.commit();
    let index = db.index(table, &format!("{name}_b"), &[2], false);
    (table, index)
}

fn keys(db: &mut Db, kv: &MemoryKv, table: Oid) -> usize {
    let rel = db.rel(table);
    let (start, end) = space_of(&mut db.kit.session, &rel).unwrap().span();
    kv.dump(&Span { start, end }).len()
}

/// What a table and its indexes take, without the versions.
fn bytes(db: &mut Db, table: Oid, version: usize) -> u64 {
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    let (start, end) = space_of(s, &rel).unwrap().span();
    let kv = RelStore::of(s).unwrap().reader(s, &rel, None).unwrap().kv;
    let stats = kv.borrow_mut().stats(&Span { start, end }).unwrap();
    stats.bytes - stats.keys * version as u64
}

fn values(db: &mut Db, table: Oid, spec: ScanSpec) -> Vec<(i32, String)> {
    let value = |r: &StoredRow| {
        let (a, b) = (r.row.need(1).unwrap(), r.row.need(2).unwrap());
        (a.as_i32().unwrap(), b.as_str().unwrap().to_owned())
    };
    db.scan(table, spec).iter().map(value).collect()
}

/// Numbers by chance, the same ones each time.
struct Chance(u64);

impl Chance {
    fn below(&mut self, most: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(0x5851_f42d_4c95_7f2d);
        (self.0 >> 33) % most
    }
}

/// Adds, changes or removes a row by what the table has, and says which outcome there was.
fn work(db: &mut Db, table: Oid, (what, key, other): (u64, i32, i32), text: &str) -> &'static str {
    let found = db.all(table);
    let at = |k: i32| found.iter().find(|r| r.row.need(1).unwrap().as_i32().unwrap() == k);
    let outcome = match at(key) {
        None => db.insert(table, row(key, text)),
        Some(old) if what < 6 => db.delete(table, &old.id),
        // The same key, or another that may be taken.
        Some(old) if what < 9 => db.update(table, &old.id, row(key, text)),
        Some(old) => db.update(table, &old.id, row(other, text)),
    };
    match outcome {
        WriteOutcome::Done(_) => "done",
        WriteOutcome::Duplicate { .. } => "duplicate",
        _ => "other",
    }
}

/// The same work on a temporary table and on one of the ranges gives the same at every step, also inside transactions
/// that are undone, with a memory that does not hold the table.
#[test]
fn a_temporary_table_does_as_any_other_and_never_reaches_the_ranges() {
    let kv = MemoryKv::new();
    let mut db = Db::new(&kv);
    db.kit.session.guc.set("temp_buffers", "4");
    let tables = [table(&mut db, "own", true), table(&mut db, "shared", false)];
    let mut chance = Chance(7);
    for round in 0..60 {
        db.begin();
        let txn = db.kit.session.txn();
        let mut depth = 0;
        for step in 0..30 {
            match chance.below(12) {
                0 => {
                    txn.sub_begin(&mut db.kit.session).unwrap();
                    depth += 1;
                }
                1 if depth > 0 => {
                    txn.sub_commit(&mut db.kit.session).unwrap();
                    depth -= 1;
                }
                2 if depth > 0 => {
                    txn.sub_abort(&mut db.kit.session).unwrap();
                    depth -= 1;
                }
                what => {
                    let how = (what, chance.below(300) as i32, chance.below(300) as i32);
                    let text = format!("{:03}-{round}-{step}", chance.below(100)).repeat(12);
                    let outcomes = tables.map(|(table, _)| work(&mut db, table, how, &text));
                    assert_eq!(outcomes[0], outcomes[1], "round {round}, step {step}");
                }
            }
            db.next();
        }
        if chance.below(3) == 0 {
            db.rollback()
        } else {
            db.commit()
        }
        let [own, shared] = tables;
        let all = values(&mut db, own.0, ScanSpec::default());
        assert_eq!(all, values(&mut db, shared.0, ScanSpec::default()), "round {round}");
        let mut other = values(&mut db, own.0, backward(by(own.1, vec![])));
        assert_eq!(other, values(&mut db, shared.0, backward(by(shared.1, vec![]))));
        other.sort();
        assert_eq!(other, all);
        let (own, shared) = (bytes(&mut db, own.0, VERSION_LEN), bytes(&mut db, shared.0, 0));
        assert!(own.abs_diff(shared) * 10 <= shared, "{own} and {shared} bytes in round {round}");
    }
    assert!(keys(&mut db, &kv, tables[1].0) > 0);
    assert_eq!(keys(&mut db, &kv, tables[0].0), 0);
    let used = db.kit.session.slot::<Usage>().local;
    assert!(used.hit > 0 && used.dirtied > 0 && used.read > 0 && used.written > 0, "{used:?}");
}

fn empty(db: &mut Db, table: Oid) {
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    s.store().truncate(s, &rel).unwrap();
}

/// The rows of a table and of its indexes in their catalog, which the transactions of the tests do not undo.
fn classes(db: &mut Db, table: Oid) -> Vec<Row> {
    let rel = db.rel(table);
    let own = std::iter::once(table).chain(rel.indexes.iter().copied());
    own.map(|oid| (*db.rel(oid).row).clone()).collect()
}

fn restore(db: &mut Db, classes: &[Row]) {
    let s = &mut db.kit.session;
    for row in classes {
        s.catalog().update(s, pg_class::RELATION_RELATION_ID, row.clone()).unwrap();
    }
}

#[test]
fn what_a_table_left_goes_when_the_transaction_commits() {
    let mut db = Db::new(&MemoryKv::new());
    let (t, _) = table(&mut db, "t", true);
    db.rows(t, (0..50).map(|n| row(n, "x")).collect());
    let held = |db: &mut Db| {
        let rel = db.rel(t);
        let s = &mut db.kit.session;
        let source = RelStore::of(s).unwrap().source;
        (db.all(t).len(), size::keys(&source, &mut db.kit.session, &rel).unwrap())
    };
    let before = classes(&mut db, t);
    db.begin();
    empty(&mut db, t);
    db.rollback();
    restore(&mut db, &before);
    assert_eq!(held(&mut db), (50, 50));
    db.begin();
    let txn = db.kit.session.txn();
    txn.sub_begin(&mut db.kit.session).unwrap();
    empty(&mut db, t);
    txn.sub_abort(&mut db.kit.session).unwrap();
    restore(&mut db, &before);
    db.commit();
    assert_eq!(held(&mut db), (50, 50));
    db.begin();
    empty(&mut db, t);
    db.commit();
    assert_eq!(held(&mut db), (0, 0));
}

#[test]
fn a_row_of_the_session_is_locked_without_waiting() {
    let mut db = Db::new(&MemoryKv::new());
    let (t, _) = table(&mut db, "t", true);
    db.rows(t, vec![row(1, "x")]);
    db.begin();
    let (rel, id) = (db.rel(t), db.all(t)[0].id.clone());
    let s = &mut db.kit.session;
    let locked = s.store().lock(s, &rel, &id, RowLock::Update, WaitPolicy::Error).unwrap();
    assert!(matches!(locked, WriteOutcome::Done(_)), "{locked:?}");
    db.commit();
}

#[test]
fn a_table_is_new_for_the_transaction_that_made_or_emptied_it() {
    let mut db = Db::new(&MemoryKv::new());
    let (t, _) = table(&mut db, "t", false);
    let is_new = |db: &mut Db| {
        let rel = db.rel(t);
        is_new_table(&mut db.kit.session, &rel).unwrap()
    };
    let txn = db.kit.session.txn();
    db.begin();
    assert!(!is_new(&mut db));
    let rel = db.rel(t);
    let s = &mut db.kit.session;
    s.store().create(s, &rel).unwrap();
    assert!(is_new(&mut db));
    // Not for one inside it, until it empties it, and the one that holds that has it when it joins.
    txn.sub_begin(&mut db.kit.session).unwrap();
    assert!(!is_new(&mut db));
    empty(&mut db, t);
    assert!(is_new(&mut db));
    txn.sub_begin(&mut db.kit.session).unwrap();
    assert!(!is_new(&mut db));
    txn.sub_commit(&mut db.kit.session).unwrap();
    txn.sub_commit(&mut db.kit.session).unwrap();
    assert!(is_new(&mut db));
    db.commit();
    db.begin();
    assert!(!is_new(&mut db));
    txn.sub_begin(&mut db.kit.session).unwrap();
    let rel = db.rel(t);
    let s = &mut db.kit.session;
    s.store().create(s, &rel).unwrap();
    txn.sub_abort(&mut db.kit.session).unwrap();
    assert!(!is_new(&mut db));
    db.commit();
}

fn file(db: &mut Db) -> Box<dyn TempFile> {
    let s = &mut db.kit.session;
    s.store().temp_file(s).unwrap()
}

#[test]
fn a_file_of_a_statement_gives_back_what_was_added() {
    let mut db = Db::new(&MemoryKv::new());
    let mut file = file(&mut db);
    let s = &mut db.kit.session;
    let all: Vec<u8> = (0..70_000u32).map(|n| (n * 7 % 251) as u8).collect();
    let mut from = 0;
    for piece in all.chunks(1_234) {
        assert_eq!(file.append(s, piece).unwrap(), from);
        from += piece.len() as u64;
    }
    for (at, len) in [(0, 10), (8_190, 5), (100, 30_000), (65_000, 5_000), (69_999, 1), (70_000, 0)]
    {
        let mut into = vec![0; len];
        file.read(s, at as u64, &mut into).unwrap();
        assert_eq!(into, all[at..at + len], "{at}");
    }
    assert!(file.read(s, 69_999, &mut [0; 2]).is_err());
    assert!(file.read(s, u64::MAX, &mut [0; 2]).is_err());
    let used = s.slot::<Usage>().temporary;
    assert_eq!(used.written, (70_000 / BLOCK) as u64);
    assert!(used.read >= 4);
}

#[test]
fn the_files_of_a_session_have_a_limit_together() {
    let mut db = Db::new(&MemoryKv::new());
    db.kit.session.guc.set("temp_file_limit", "16");
    let (mut one, mut two) = (file(&mut db), file(&mut db));
    let s = &mut db.kit.session;
    one.append(s, &[1; BLOCK]).unwrap();
    two.append(s, &[2; BLOCK]).unwrap();
    // Less than a block does not reach the disk.
    two.append(s, &[2; 100]).unwrap();
    let e = one.append(s, &[1; BLOCK]).unwrap_err();
    assert_eq!(e.code, states::CONFIGURATION_LIMIT_EXCEEDED);
    assert_eq!(e.message, "temporary file size exceeds \"temp_file_limit\" (16kB)");
    drop(one);
    two.append(s, &[2; BLOCK]).unwrap();
}

#[test]
fn a_file_leaves_the_disk_when_it_is_dropped() {
    let mut db = Db::new(&MemoryKv::new());
    let disk = MemoryDisk::default();
    let s = &mut db.kit.session;
    let mut file = super::open(s, Rc::new(disk.clone()));
    file.append(s, &[3; 3 * BLOCK + 1]).unwrap();
    assert_eq!(disk.held(), 3 * BLOCK as u64);
    drop(file);
    assert_eq!(disk.held(), 0);
}
