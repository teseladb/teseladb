use teseladb_rel_core::ids::pg_type::{BOOLOID, INT4OID, JSONBOID, TEXTOID};
use teseladb_rel_core::ids::{pg_am, pg_class, pg_index};
use teseladb_rel_core::services::{ScanSpec, WriteOutcome};
use teseladb_rel_core::{Datum, FnTable, Oid, Row, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Const, Node, to_text};

use crate::kv::memory::MemoryKv;
use crate::testing::{Db, backward, by, condition};

const COLUMNS: [(&str, Oid); 3] = [("id", INT4OID), ("n", INT4OID), ("name", TEXTOID)];

fn row(id: i32, n: Option<i32>, name: &str) -> Vec<Option<Datum>> {
    vec![Some(id.into()), n.map(Datum::from), Some(name.into())]
}

fn db() -> (Db, Oid) {
    let mut db = Db::new(&MemoryKv::new());
    // The only expression of these tests: whether `id` is more than 2, or twice it.
    db.kit.session.slot::<Pipeline>().evaluate = |_, node, row| {
        let id = row.need(1)?.as_i32()?;
        let text = to_text(node);
        Ok(Some(if text.contains("16") { Datum::Bool(id > 2) } else { (id * 2).into() }))
    };
    let table = db.table(&COLUMNS, &["id"]);
    (db, table)
}

fn taken(outcome: &WriteOutcome, by: Oid) -> bool {
    matches!(outcome, WriteOutcome::Duplicate { index, .. } if *index == by)
}

/// Noise that does not compress.
fn noise(size: usize) -> String {
    let mut seed = 3u64;
    (0..size)
        .map(|_| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(11);
            char::from(b' ' + (seed >> 41) as u8 % 90)
        })
        .collect()
}

/// The schema, the table and the constraint an error is of.
fn names(error: &SqlError) -> [Option<&str>; 3] {
    let f = &error.fields;
    [&f.schema, &f.table, &f.constraint].map(|name| name.as_deref())
}

#[test]
fn an_entry_too_large_is_refused_as_in_the_reference() {
    let (mut db, t) = db();
    db.index(t, "t_name", &[3], false);
    db.rows(t, vec![row(1, None, &noise(2692)), row(2, None, &"a".repeat(100_000))]);
    db.begin();
    let rel = db.rel(t);
    let s = &mut db.kit.session;
    let long = Row(row(3, None, &noise(2693)));
    let error = s.store().insert(s, &rel, &long, None).unwrap_err();
    assert_eq!(error.code, states::PROGRAM_LIMIT_EXCEEDED);
    assert_eq!(
        error.message,
        "index row size 2712 exceeds btree version 4 maximum 2704 for index \"t_name\""
    );
    let detail = "Index row references tuple (0,3) in relation \"t\".";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
    assert_eq!(names(&error), ["public", "t", "t_name"].map(Some));
}

#[test]
fn a_unique_index_can_hold_one_null_or_many() {
    let (mut db, t) = db();
    let many = db.index_with(t, &[2], true, &[]).unwrap();
    db.rows(t, vec![row(1, None, "a"), row(2, None, "b"), row(3, Some(1), "c")]);
    db.begin();
    assert!(taken(&db.insert(t, row(4, Some(1), "d")), many));
    db.rollback();
    let one = [(pg_index::INDNULLSNOTDISTINCT, Datum::Bool(true))];
    let error = db.index_with(t, &[2], true, &one).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(names(&error)[..2], ["public", "t"].map(Some));
}

#[test]
fn an_index_has_the_rows_of_its_condition() {
    let (mut db, t) = db();
    let node = Node::Const(Box::new(Const {
        consttype: BOOLOID,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen: 1,
        constbyval: true,
        constvalue: Some(Datum::Bool(true)),
        location: -1,
    }));
    let changes = [(pg_index::INDPRED, Datum::text(to_text(&node)))];
    let index = db.index_with(t, &[2], true, &changes).unwrap();
    db.rows(t, vec![row(1, Some(5), "a"), row(2, Some(5), "b"), row(3, Some(5), "c")]);
    assert_eq!(db.firsts(t, by(index, vec![])), [3]);
    db.begin();
    assert!(taken(&db.insert(t, row(4, Some(5), "d")), index));
}

#[test]
fn an_entry_carries_the_columns_included() {
    let (mut db, t) = db();
    let changes = [(pg_index::INDNKEYATTS, Datum::from(1i16))];
    let index = db.index_with(t, &[2, 3], true, &changes).unwrap();
    db.rows(t, vec![row(1, Some(5), "a"), row(2, Some(6), "b")]);
    // They are not of the key: another value of one is no other row.
    db.begin();
    assert!(taken(&db.insert(t, row(3, Some(5), "z")), index));
    db.rollback();
    let spec = ScanSpec { index_only: true, columns: Some(vec![2, 3]), ..by(index, vec![]) };
    let rows = db.scan(t, spec);
    assert_eq!(rows[1].row.0, [None, Some(6.into()), Some("b".into())]);
}

#[test]
fn a_hash_index_finds_by_equality() {
    let (mut db, t) = db();
    let index = db.kit.index(t, "t_hash", &[3], false);
    db.change(
        pg_class::RELATION_RELATION_ID,
        index,
        &[(pg_class::RELAM, pg_am::HASH_AM_OID.into())],
    );
    db.rows(t, vec![row(1, None, "a"), row(2, None, "b"), row(3, None, "a")]);
    db.begin();
    db.build(t, index).unwrap();
    db.commit();
    let name = |v: &str| vec![condition(1, 1, TEXTOID, Some(v.into()))];
    assert_eq!(db.firsts(t, by(index, name("a"))), [1, 3]);
    assert!(db.firsts(t, by(index, name("c"))).is_empty());
    assert!(db.try_scan(t, by(index, vec![])).is_err());
}

/// A comparison of `jsonb` by the last byte, which no key of the store does.
fn by_last_byte() -> FnTable {
    let mut functions = FnTable::default();
    functions.add(&[("jsonb_cmp", |_, c| {
        let last = |n| Ok::<_, teseladb_rel_core::SqlError>(c.arg_bytes(n)?.last().copied());
        Ok(Some((last(0)?.cmp(&last(1)?) as i32).into()))
    })]);
    functions
}

fn last_byte(s: &mut Db, t: Oid, keys: Vec<teseladb_rel_core::services::ScanKey>) -> Vec<i32> {
    let index = s.rel(t).indexes[1];
    s.firsts(t, by(index, keys))
}

#[test]
fn a_class_with_its_own_function_gives_its_order() -> SqlResult<()> {
    let mut db = Db::with(&MemoryKv::new(), by_last_byte());
    let t = db.table(&[("id", INT4OID), ("j", JSONBOID)], &["id"]);
    db.index(t, "t_j", &[2], false);
    let row = |id: i32, j: Option<&str>| vec![Some(id.into()), j.map(Datum::bytes)];
    db.rows(t, vec![row(1, Some("a3")), row(2, Some("b1")), row(3, None), row(4, Some("c2"))]);
    assert_eq!(last_byte(&mut db, t, vec![]), [2, 4, 1, 3]);
    let index = db.rel(t).indexes[1];
    let spec = ScanSpec { columns: Some(vec![1]), index_only: true, ..by(index, vec![]) };
    let rows = db.scan(t, backward(spec));
    let ids: Vec<_> = rows.iter().map(|r| r.row.0.clone()).collect();
    assert_eq!(ids, [3, 1, 4, 2].map(|n: i32| vec![Some(n.into()), None]));
    let rel = db.rel(t);
    let s = &mut db.kit.session;
    use teseladb_rel_core::services::Direction::{Backward, Forward};
    let mut scan = s.store().scan(s, &rel, by(index, vec![]))?;
    let mut go = |direction| {
        let row = scan.next(s, direction).unwrap()?;
        Some(row.row.need(1).unwrap().as_i32().unwrap())
    };
    assert_eq!((go(Forward), go(Forward), go(Backward)), (Some(2), Some(4), Some(2)));
    assert_eq!((go(Backward), go(Backward), go(Forward)), (None, None, Some(2)));
    Ok(())
}

/// Two sessions with a table whose `n` cannot be repeated, by an exclusion constraint.
fn excluding(immediate: bool) -> (Db, Db, Oid, Oid) {
    let kv = MemoryKv::new();
    let (mut a, mut b) = (Db::new(&kv), Db::new(&kv));
    let (mut table, mut index) = (Oid::INVALID, Oid::INVALID);
    for db in [&mut a, &mut b] {
        table = db.table(&COLUMNS, &["id"]);
        index = db.kit.index(table, "t_excl", &[2], false);
        db.exclude(table, index, (Oid(1978), Oid(96)), immediate);
    }
    a.begin();
    a.build(table, index).unwrap();
    a.commit();
    (a, b, table, index)
}

#[test]
fn an_exclusion_is_looked_at_with_each_row() {
    let (mut a, mut b, t, index) = excluding(true);
    a.rows(t, vec![row(1, Some(1), "a"), row(2, Some(2), "b"), row(3, None, "c")]);
    a.begin();
    let rel = a.rel(t);
    let s = &mut a.kit.session;
    let one = Row(row(4, Some(1), "d"));
    let outcome = s.store().insert(s, &rel, &one, Some(&[index])).unwrap();
    assert!(taken(&outcome, index));
    a.next();
    // With the caller waiting for it, nothing is written.
    assert_eq!(a.all(t).len(), 3);
    let rows = a.all(t);
    assert!(taken(&a.update(t, &rows[1].id, row(2, Some(1), "b")), index));
    a.rollback();
    a.begin();
    assert!(matches!(a.update(t, &rows[0].id, row(1, Some(1), "z")), WriteOutcome::Done(_)));
    a.next();
    assert!(matches!(a.insert(t, row(5, None, "e")), WriteOutcome::Done(_)));
    a.commit();
    // Another transaction is writing one: it is waited for.
    for undone in [true, false] {
        a.begin();
        assert!(matches!(a.insert(t, row(7, Some(7), "g")), WriteOutcome::Done(_)));
        b.begin();
        b.ranges
            .kv
            .on_wait(move |kv, txn| if undone { kv.rollback(txn, 0) } else { kv.commit(txn) });
        let outcome = b.insert(t, row(8, Some(7), "h"));
        assert_eq!(taken(&outcome, index), !undone, "{outcome:?}");
        b.rollback();
    }
    // And so is one that is removing it.
    for undone in [true, false] {
        let old = a.all(t).into_iter().find(|r| r.row.get(1) == Some(&7.into())).unwrap();
        a.begin();
        assert!(matches!(a.delete(t, &old.id), WriteOutcome::Done(_)));
        b.begin();
        b.ranges
            .kv
            .on_wait(move |kv, txn| if undone { kv.rollback(txn, 0) } else { kv.commit(txn) });
        let outcome = b.insert(t, row(8, Some(7), "h"));
        assert_eq!(taken(&outcome, index), undone, "{outcome:?}");
        b.rollback();
    }
}

#[test]
fn a_constraint_checked_later_lets_the_rows_in() {
    let (mut a, _, t, index) = excluding(false);
    let unique = a.index_with(t, &[2], true, &[(pg_index::INDIMMEDIATE, false.into())]).unwrap();
    a.begin();
    let ids = [1, 2].map(|id| match a.insert(t, row(id, Some(3), "a")) {
        WriteOutcome::Done(id) => id,
        other => panic!("{other:?}"),
    });
    a.next();
    let rel = a.rel(t);
    let s = &mut a.kit.session;
    for index in [index, unique] {
        let found = s.store().check_unique(s, &rel, index, &ids[1]).unwrap();
        assert_eq!(found.as_ref(), Some(&ids[0]));
    }
    assert!(matches!(a.delete(t, &ids[0]), WriteOutcome::Done(_)));
    a.next();
    let s = &mut a.kit.session;
    for index in [index, unique] {
        assert_eq!(s.store().check_unique(s, &rel, index, &ids[1]).unwrap(), None);
        assert_eq!(s.store().check_unique(s, &rel, index, &ids[0]).unwrap(), None);
    }
    a.commit();
}

#[test]
fn a_constraint_is_not_made_over_rows_against_it() {
    let (mut db, t) = db();
    db.rows(t, vec![row(1, Some(3), "a"), row(2, None, "b"), row(3, Some(3), "c")]);
    let later = [(pg_index::INDIMMEDIATE, false.into())];
    let error = db.index_with(t, &[2], true, &later).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    let index = db.kit.index(t, "t_excl", &[2], false);
    db.exclude(t, index, (Oid(1978), Oid(96)), true);
    db.begin();
    let error = db.build(t, index).unwrap_err();
    assert_eq!(error.code, states::EXCLUSION_VIOLATION);
    assert_eq!(error.message, "could not create exclusion constraint \"t_excl\"");
}

#[test]
fn a_function_of_a_user_says_what_is_repeated() {
    let mut db = Db::with(&MemoryKv::new(), by_last_byte());
    let t = db.table(&[("id", INT4OID), ("j", JSONBOID)], &["id"]);
    let index = db.index(t, "t_j", &[2], true);
    let row = |id: i32, j: Option<&str>| vec![Some(id.into()), j.map(Datum::bytes)];
    db.rows(t, vec![row(1, Some("a3")), row(2, None), row(3, None)]);
    db.begin();
    assert!(taken(&db.insert(t, row(4, Some("b3"))), index));
    db.rollback();
    db.rows(t, vec![row(4, Some("b4"))]);
}
