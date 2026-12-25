use teseladb_rel_core::ids::pg_am::BRIN_AM_OID;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::ids::{pg_class, pg_index};
use teseladb_rel_core::services::{ScanKey, ScanSpec, StoredRow, WriteOutcome};
use teseladb_rel_core::{FnTable, Store, functions as f, states};

use super::*;
use crate::kv::memory::MemoryKv;
use crate::testing::{Db, by, condition};

fn row(id: i32, value: i32) -> Vec<Option<Datum>> {
    vec![Some(id.into()), Some(value.into())]
}

fn numbers(row: &StoredRow) -> (i32, i32) {
    let number = |column| row.row.need(column).unwrap().as_i32().unwrap();
    (number(1), number(2))
}

/// A table with some rows and an index of its second column that has just been written in the catalog.
fn started(db: &mut Db, rows: i32, unique: bool) -> (Oid, Oid) {
    let table = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    db.rows(table, (0..rows).map(|i| row(i, i)).collect());
    let index = db.kit.index(table, "t_n", &[2], unique);
    let changes = [(pg_index::INDISREADY, false.into()), (pg_index::INDISVALID, false.into())];
    db.change(pg_index::INDEX_RELATION_ID, index, &changes);
    db.begin();
    prepare(&mut db.kit.session, index).unwrap();
    db.commit();
    (table, index)
}

fn entries(db: &mut Db, index: Oid) -> usize {
    let (reader, index) = open(&mut db.kit.session, index).unwrap();
    let span = Span::prefix(reader.table.space.part(index.part));
    let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default()).unwrap();
    std::iter::from_fn(|| cursor.next().unwrap()).count()
}

/// The index gives the rows of the table and no other.
fn check(db: &mut Db, (table, index): (Oid, Oid)) {
    let sorted = |mut rows: Vec<(i32, i32)>| {
        rows.sort_unstable();
        rows
    };
    let all: Vec<_> = db.all(table).iter().map(numbers).collect();
    let found = db.scan(table, by(index, Vec::new())).iter().map(numbers).collect();
    assert!(sorted(found) == sorted(all));
}

/// Changes, removes and adds rows, others each time.
fn change(s: &mut Session, table: Oid, turn: i32) -> SqlResult<()> {
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    let (rel, store) = (s.relation(table)?, s.store());
    let mut scan = store.scan(s, &rel, ScanSpec::default())?;
    let mut rows = Vec::new();
    while let Some(row) = scan.next(s, Default::default())? {
        rows.push(row);
    }
    for stored in rows {
        let (id, _) = numbers(&stored);
        let done = match (id + turn) % 37 {
            0 => store.delete(s, &rel, &stored.id, WaitPolicy::Block)?,
            1 => {
                let new = Row(row(id, 100_000 * turn + id));
                store.update(s, &rel, &stored.id, &new, WaitPolicy::Block)?
            }
            _ => continue,
        };
        assert!(matches!(done, WriteOutcome::Done(_)), "{done:?}");
    }
    for id in 0..5 {
        let id = 10_000 * turn + id;
        store.insert(s, &rel, &Row(row(id, -id)), None)?;
    }
    txn.commit(s)
}

/// The table that changes while the nodes are waited for, and how many times it has.
#[derive(Default)]
struct Changing(Oid, i32);

fn meanwhile(s: &mut Session) -> SqlResult<()> {
    let Changing(table, turn) = s.slot::<Changing>();
    *turn += 1;
    let (table, turn) = (*table, *turn);
    change(s, table, turn)
}

#[test]
fn an_index_made_while_the_rows_change_has_them_all() {
    for (unique, brin) in [(false, false), (true, false), (false, true)] {
        let mut table = FnTable::default();
        crate::register(&mut table);
        teseladb_rel_types::register(&mut table);
        let mut db = Db::with(&MemoryKv::new(), table);
        let of = started(&mut db, 1500, unique);
        if brin {
            let method = [(pg_class::RELAM, BRIN_AM_OID.into())];
            db.change(pg_class::RELATION_RELATION_ID, of.1, &method);
            let s = &mut db.kit.session;
            let class = crate::key::default_class(s, BRIN_AM_OID, INT4OID).unwrap().unwrap();
            let class = crate::testing::vector(class);
            db.change(pg_index::INDEX_RELATION_ID, of.1, &[(pg_index::INDCLASS, class)]);
        }
        let s = &mut db.kit.session;
        *s.slot::<Changing>() = Changing(of.0, 0);
        db.ranges.meanwhile.set(Some(meanwhile));
        assert_eq!(state_of(s, of.1).unwrap(), State::DeleteOnly);
        build(s, of.1).unwrap();
        assert_eq!(s.slot::<Changing>().1, 3);
        assert_eq!(state_of(s, of.1).unwrap(), State::Public);
        check(&mut db, of);
        // There is nothing left to do.
        db.ranges.meanwhile.set(None);
        build(&mut db.kit.session, of.1).unwrap();
        let key = condition(1, 3, INT4OID, Some(790.into()));
        let key = ScanKey { function: f::F_INT4EQ, ..key };
        assert_eq!(db.firsts(of.0, by(of.1, vec![key])).len(), 1);
    }
}

#[test]
fn who_only_removes_leaves_no_entry_behind() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 100, false);
    change(&mut db.kit.session, of.0, 1).unwrap();
    assert_eq!(entries(&mut db, of.1), 0);
    let s = &mut db.kit.session;
    alone(s, |s| set(s, of.1, State::WriteOnly)).unwrap();
    change(s, of.0, 2).unwrap();
    assert!(entries(&mut db, of.1) > 0);
    // A node that has not seen the last state removes what another wrote.
    alone(&mut db.kit.session, |s| set(s, of.1, State::DeleteOnly)).unwrap();
    db.begin();
    for stored in db.all(of.0) {
        db.delete(of.0, &stored.id);
    }
    db.commit();
    assert_eq!(entries(&mut db, of.1), 0);
}

#[test]
fn a_backfill_goes_on_from_where_it_stopped() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 1300, true);
    let s = &mut db.kit.session;
    alone(s, |s| set(s, of.1, State::WriteOnly)).unwrap();
    assert!(matches!(alone(s, |s| batch(s, of.1, None)).unwrap().then, Then::Next));
    // What a batch that is undone wrote is not there.
    let stopped = alone(s, |s| {
        batch(s, of.1, None)?;
        Err::<(), _>(SqlError::internal("stopped"))
    });
    assert_eq!(stopped.unwrap_err().message, "stopped");
    assert_eq!(entries(&mut db, of.1), BATCH);
    let s = &mut db.kit.session;
    change(s, of.0, 1).unwrap();
    assert!(matches!(alone(s, |s| batch(s, of.1, None)).unwrap().then, Then::Next));
    change(s, of.0, 2).unwrap();
    build(s, of.1).unwrap();
    check(&mut db, of);
}

#[test]
fn two_rows_alike_stop_a_unique_index_until_one_goes() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 700, true);
    // One pair in the same batch, and one in two of them.
    for (id, like) in [(5000, 3), (5001, 690)] {
        db.rows(of.0, vec![row(id, like)]);
    }
    for left in [5001, 5000] {
        let error = build(&mut db.kit.session, of.1).unwrap_err();
        assert_eq!(error.code, states::UNIQUE_VIOLATION);
        assert_eq!(error.message, "could not create unique index \"t_n\"");
        assert_eq!(state_of(&mut db.kit.session, of.1).unwrap(), State::DeleteOnly);
        assert_eq!(entries(&mut db, of.1), 0);
        db.begin();
        for stored in db.all(of.0) {
            if numbers(&stored).0 == left {
                db.delete(of.0, &stored.id);
            }
        }
        db.commit();
    }
    build(&mut db.kit.session, of.1).unwrap();
    check(&mut db, of);
}

#[test]
fn a_row_does_not_change_while_its_entry_is_written() {
    let kv = MemoryKv::new();
    let mut db = Db::new(&kv);
    let of = started(&mut db, 10, false);
    alone(&mut db.kit.session, |s| set(s, of.1, State::WriteOnly)).unwrap();
    // The other session has a catalog of its own, with the same tables.
    let mut other = Db::new(&kv);
    let same = other.kit.table("t", &[("id", INT4OID), ("n", INT4OID)], &["id"]);
    assert_eq!(same, of.0);
    let id = other.all(same)[4].id.clone();
    db.begin();
    assert!(matches!(batch(&mut db.kit.session, of.1, None).unwrap().then, Then::Next));
    other.begin();
    let rel = other.rel(same);
    let store = other.kit.session.store();
    let new = Row(row(4, 44));
    let done = store.update(&mut other.kit.session, &rel, &id, &new, WaitPolicy::Skip);
    assert!(matches!(done.unwrap(), WriteOutcome::WouldBlock));
    other.rollback();
    db.commit();
}

#[test]
fn an_index_leaves_before_it_is_dropped() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 300, false);
    build(&mut db.kit.session, of.1).unwrap();
    let s = &mut db.kit.session;
    *s.slot::<Changing>() = Changing(of.0, 0);
    db.ranges.meanwhile.set(Some(meanwhile));
    leave(s, of.1).unwrap();
    assert_eq!(s.slot::<Changing>().1, 2);
    assert_eq!(state_of(s, of.1).unwrap(), State::Gone);
    assert!(build(s, of.1).is_err());
    leave(s, of.1).unwrap();
    db.begin();
    // Inside a transaction there is no waiting for the others.
    let inside = alone(&mut db.kit.session, |_| Ok(()));
    assert!(inside.is_err());
    let rel = db.rel(of.1);
    let store = db.kit.session.store();
    Store::drop(&*store, &mut db.kit.session, &rel).unwrap();
    db.commit();
}

#[test]
fn each_step_reads_at_a_snapshot_of_its_own() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 300, false);
    db.ranges.snapshots.set(Some(0));
    build(&mut db.kit.session, of.1).unwrap();
    db.ranges.snapshots.set(None);
    check(&mut db, of);
    db.ranges.snapshots.set(Some(0));
    leave(&mut db.kit.session, of.1).unwrap();
    assert_eq!(db.ranges.snapshots.get(), Some(0));
}

#[test]
fn the_catalogs_are_only_read_in_a_transaction() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 20, false);
    db.ranges.strict.set(true);
    build(&mut db.kit.session, of.1).unwrap();
    db.ranges.strict.set(false);
    check(&mut db, of);
    db.ranges.strict.set(true);
    leave(&mut db.kit.session, of.1).unwrap();
    db.begin();
    assert_eq!(
        State::of(db.kit.session.relation(of.1).unwrap().index.as_ref().unwrap()),
        Ok(State::Gone)
    );
}

/// `DefineIndex` waits for who writes in the table, and `index_drop` for whoever has it, before each step.
#[test]
fn who_has_the_table_is_waited_for_before_each_step() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 20, false);
    build(&mut db.kit.session, of.1).unwrap();
    assert_eq!(db.ranges.lockers.take(), vec![(of.0, lock::SHARE); 2]);
    leave(&mut db.kit.session, of.1).unwrap();
    assert_eq!(db.ranges.lockers.take(), vec![(of.0, lock::ACCESS_EXCLUSIVE); 2]);
}

/// What the index was when the older snapshots were waited for, with its entries.
#[derive(Default)]
struct Waited(Oid, Option<(State, usize)>);

#[test]
fn an_index_is_not_read_while_there_are_snapshots_older_than_its_entries() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 1_200, false);
    let s = &mut db.kit.session;
    *s.slot::<Waited>() = Waited(of.1, None);
    db.ranges.older.set(Some(|s| {
        let index = s.slot::<Waited>().0;
        let state = state_of(s, index)?;
        let (reader, open) = open(s, index)?;
        let span = Span::prefix(reader.table.space.part(open.part));
        let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default())?;
        let entries = std::iter::from_fn(|| cursor.next().unwrap()).count();
        s.slot::<Waited>().1 = Some((state, entries));
        Ok(())
    }));
    build(s, of.1).unwrap();
    assert_eq!(s.slot::<Waited>().1, Some((State::WriteOnly, 1_200)));
    check(&mut db, of);
}

#[test]
fn what_was_left_is_removed_without_the_snapshot_of_a_statement() {
    let mut db = Db::new(&MemoryKv::new());
    let of = started(&mut db, 20, false);
    build(&mut db.kit.session, of.1).unwrap();
    leave(&mut db.kit.session, of.1).unwrap();
    let index = db.rel(of.1);
    db.ranges.snapshots.set(Some(0));
    db.begin();
    let store = db.kit.session.store();
    Store::drop(&*store, &mut db.kit.session, &index).unwrap();
    db.commit();
}

#[test]
fn what_cannot_commit_leaves_no_transaction_open() {
    let mut db = Db::new(&MemoryKv::new());
    let s = &mut db.kit.session;
    let failed: SqlResult<()> = alone(s, |s| {
        let refuse = |_: &mut Session, commit: bool| match commit {
            true => Err(SqlError::internal("its node did not answer")),
            false => Ok(()),
        };
        s.txn().at_end(s, Box::new(refuse));
        Ok(())
    });
    assert_eq!(failed.unwrap_err().message, "its node did not answer");
    assert_eq!(s.txn().depth(s), 0);
    // The session goes on with the next one.
    alone(s, |_| Ok(())).unwrap();
}
