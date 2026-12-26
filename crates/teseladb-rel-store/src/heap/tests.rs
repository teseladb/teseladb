use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::services::{Change, RowId, RowLock, ScanSpec, WaitPolicy, WriteOutcome};
use teseladb_rel_core::{Datum, Oid, Row};

use super::ctid;
use crate::kv::memory::MemoryKv;
use crate::kv::{KvWrite, ReadAt, Span, WriteBatch};
use crate::testing::{Db, by, condition};

const COLUMNS: [(&str, Oid); 2] = [("id", INT4OID), ("name", TEXTOID)];

fn row(id: i32, name: &str) -> Vec<Option<Datum>> {
    vec![Some(id.into()), Some(name.into())]
}

fn done(outcome: WriteOutcome) -> RowId {
    match outcome {
        WriteOutcome::Done(id) => id,
        other => panic!("{other:?}"),
    }
}

/// Two sessions over the same ranges, with the same table.
fn two(key: &[&str], unique: bool) -> (Db, Db, Oid) {
    let kv = MemoryKv::new();
    let (mut a, mut b) = (Db::new(&kv), Db::new(&kv));
    let table = a.table(&COLUMNS, key);
    assert_eq!(b.kit.table("t", &COLUMNS, key), table);
    if unique {
        let index = a.index(table, "t_name", &[2], true);
        assert_eq!(b.kit.index(table, "t_name", &[2], true), index);
    }
    (a, b, table)
}

#[test]
fn rows_added_together_are_one_batch() {
    for key in [&[][..], &["id"]] {
        let kv = MemoryKv::new();
        let mut a = Db::new(&kv);
        let t = a.table(&COLUMNS, key);
        a.index(t, "t_name", &[2], true);
        let rows: Vec<Row> = (0..500).map(|i| Row(row(i, &format!("n{i}")))).collect();
        a.begin();
        let before = kv.batches();
        let ids = a.insert_all(t, &rows).unwrap();
        assert_eq!(kv.batches() - before, 1, "each row waited for its own write");
        a.next();
        let mut all = a.all(t);
        all.sort_by_key(|r| ids.iter().position(|id| *id == r.id));
        assert_eq!(all.iter().map(|r| r.row.clone()).collect::<Vec<_>>(), rows);
        // Each one is where it says.
        done(a.delete(t, &ids[7]));
        a.commit();
        assert_eq!(a.all(t).len(), 499);
    }
}

#[test]
fn rows_added_together_say_which_one_was_there() {
    let (mut a, _, t) = two(&["id"], true);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    let index = a.rel(t).indexes[1];
    let owner = a.rel(t).indexes[0];
    let first = a.all(t)[0].id.clone();
    let some =
        |rows: &[(i32, &str)]| rows.iter().map(|(id, n)| Row(row(*id, n))).collect::<Vec<_>>();
    // The key of another row, in its place; the name of another; and two of them with the same key, the first of all to fail.
    let cases = [
        (some(&[(3, "c"), (4, "d"), (1, "e"), (5, "a")]), 2, owner, Some(first.clone())),
        (some(&[(3, "c"), (4, "a"), (5, "e")]), 1, index, Some(first)),
        (some(&[(3, "c"), (4, "d"), (3, "e"), (1, "f")]), 2, owner, None),
        (some(&[(3, "c"), (4, "c")]), 1, index, None),
    ];
    for (rows, place, of, holder) in cases {
        a.begin();
        let (at, outcome) = a.insert_all(t, &rows).unwrap_err();
        let WriteOutcome::Duplicate { index, existing } = outcome else { panic!("{outcome:?}") };
        assert_eq!((at, index), (place, of));
        if holder.is_some() {
            assert_eq!(existing, holder);
        }
        a.rollback();
    }
    assert_eq!(a.all(t).len(), 2);
}

#[test]
fn changes_made_together_are_one_batch() {
    for key in [&[][..], &["id"]] {
        let (mut a, _, t) = two(key, true);
        a.rows(t, (0..300).map(|i| row(i, &format!("n{i}"))).collect());
        let old = a.all(t);
        let changes: Vec<Change> = (0..300)
            .zip(&old)
            .map(|(i, stored)| match i % 3 {
                0 => Change::Update(stored.id.clone(), Row(row(i, &format!("m{i}")))),
                1 => Change::Update(stored.id.clone(), Row(row(i + 1000, &format!("n{i}")))),
                _ => Change::Delete(stored.id.clone()),
            })
            .chain([Change::Insert(Row(row(5000, "new")))])
            .collect();
        a.begin();
        let ids = a.change_all(t, &changes).unwrap();
        assert_eq!(ids.len(), 301);
        a.next();
        let mut left = a.firsts(t, ScanSpec::default());
        left.sort_unstable();
        let mut wanted: Vec<i32> =
            (0..100).flat_map(|i| [3 * i, 3 * i + 1001]).chain([5000]).collect();
        wanted.sort_unstable();
        assert_eq!(left, wanted);
        // Each one is where it says, and the names that were left can be used again.
        done(a.delete(t, &ids[1]));
        done(a.insert(t, row(9000, "n0")));
        a.commit();
        assert_eq!(a.all(t).len(), 201);
    }
}

#[test]
fn a_change_does_not_wait_for_a_lock_of_its_own() {
    let kv = MemoryKv::new();
    let mut a = Db::new(&kv);
    let t = a.table(&COLUMNS, &["id"]);
    a.rows(t, (0..40).map(|i| row(i, "a")).collect());
    let all = a.all(t);
    a.begin();
    for (count, changes) in [(1, 0..1), (1, 1..2), (1, 2..30)] {
        let before = kv.batches();
        match changes.len() {
            1 if changes.start == 0 => drop(done(a.update(t, &all[0].id, row(0, "b")))),
            1 => drop(done(a.delete(t, &all[1].id))),
            _ => {
                let changes: Vec<_> = changes.map(|i| Change::Delete(all[i].id.clone())).collect();
                a.change_all(t, &changes).unwrap();
            }
        }
        assert_eq!(kv.batches() - before, count);
    }
    a.commit();
    assert_eq!(a.all(t).len(), 11);
}

#[test]
fn changes_that_cannot_go_together_write_nothing() {
    let (mut a, mut b, t) = two(&["id"], true);
    a.rows(t, vec![row(1, "a"), row(2, "b"), row(3, "c"), row(4, "d")]);
    let old = a.all(t);
    b.begin();
    let changed = b.all(t);
    done(b.update(t, &changed[3].id, row(4, "e")));
    b.commit();
    let update = |at: usize, id, name: &str| Change::Update(old[at].id.clone(), Row(row(id, name)));
    let delete = |at: usize| Change::Delete(old[at].id.clone());
    for wrong in [
        // The key of a row that stays, that of one that goes with it, the name of another, the same row twice, and a row that
        // another transaction changed.
        update(1, 3, "b"),
        update(1, 1, "b"),
        update(1, 2, "c"),
        delete(0),
        delete(3),
    ] {
        a.begin();
        assert_eq!(a.change_all(t, &[delete(0), wrong]), None);
        a.next();
        assert_eq!(a.firsts(t, ScanSpec::default()), [1, 2, 3, 4]);
        a.commit();
    }
}

#[test]
fn the_rows_that_have_the_keys_of_new_ones_are_found_together() {
    let (mut a, _, t) = two(&["id"], true);
    let (key, name) = (a.rel(t).indexes[0], a.rel(t).indexes[1]);
    a.rows(t, vec![row(1, "a"), row(2, "b"), row(3, "c")]);
    let old = a.all(t);
    let id = |at: usize| Some(old[at].id.clone());
    let new = [Row(row(1, "z")), Row(row(9, "b")), Row(row(8, "y")), Row(row(3, "a"))];
    a.begin();
    let found = a.holders(t, &new, &[key]).unwrap();
    assert_eq!(found, [id(0), None, None, id(2)]);
    let found = a.holders(t, &new, &[name]).unwrap();
    assert_eq!(found, [None, id(1), None, id(0)]);
    // Of two indexes, any of the rows will do: the change that is made with it says the rest.
    let found = a.holders(t, &new, &[key, name]).unwrap();
    assert_eq!(found[..3], [id(0), id(1), None]);
    assert!(found[3] == id(0) || found[3] == id(2));
    a.commit();
    // A row that moved is left for each one to say.
    a.begin();
    done(a.update(t, &old[0].id, row(7, "a")));
    a.next();
    assert_eq!(a.holders(t, &new, &[key]), None);
    a.commit();
}

#[test]
fn a_command_does_not_see_its_own_writes() {
    for key in [&[][..], &["id"]] {
        let (mut a, mut b, t) = two(key, false);
        a.begin();
        done(a.insert(t, row(2, "b")));
        assert!(a.all(t).is_empty());
        a.next();
        done(a.insert(t, row(1, "a")));
        assert_eq!(a.firsts(t, ScanSpec::default()), [2]);
        assert!(b.all(t).is_empty());
        a.commit();
        // By the key, or in the order they came.
        assert_eq!(
            b.firsts(t, ScanSpec::default()),
            if key.is_empty() { vec![2, 1] } else { vec![1, 2] }
        );
        let rows = b.all(t);
        assert!(rows.iter().all(|r| r.xmin == rows[0].xmin && r.xmin > 0));
        assert_ne!(rows[0].ctid, rows[1].ctid);
    }
}

#[test]
fn a_row_changes_and_goes_with_its_entries() {
    let (mut a, _, t) = two(&["id"], true);
    let index = a.rel(t).indexes[1];
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    let old = a.all(t)[0].clone();
    a.begin();
    let id = done(a.update(t, &old.id, row(1, "z")));
    a.next();
    let new = a.all(t)[0].clone();
    assert_eq!((&new.id, new.row.0), (&id, row(1, "z")));
    assert!(new.ctid != old.ctid && new.xmin != old.xmin);
    let name = |n: &str| by(index, vec![condition(1, 3, TEXTOID, Some(n.into()))]);
    assert_eq!(a.firsts(t, name("z")), [1]);
    assert!(a.firsts(t, name("a")).is_empty());
    // The name it left is free, and the one it has is not.
    done(a.insert(t, row(3, "a")));
    let taken = a.insert(t, row(4, "z"));
    assert!(matches!(taken, WriteOutcome::Duplicate { index: i, existing: Some(e) }
        if i == index && e == id));
    a.next();
    done(a.delete(t, &id));
    a.next();
    assert_eq!(a.firsts(t, by(index, vec![])), [3, 2]);
    a.rollback();
    assert_eq!(a.firsts(t, by(index, vec![])), [1, 2]);
}

#[test]
fn a_key_that_changes_leaves_a_trail() {
    let (mut a, mut b, t) = two(&["id"], true);
    a.rows(t, vec![row(1, "a"), row(5, "b")]);
    let old = b.all(t)[0].clone();
    a.begin();
    let id = done(a.update(t, &old.id, row(2, "a")));
    a.next();
    let id = done(a.update(t, &id, row(3, "a")));
    a.commit();
    assert_eq!(a.firsts(t, ScanSpec::default()), [3, 5]);
    b.begin();
    // Who read the first version learns where the row is.
    assert!(matches!(b.update(t, &old.id, row(9, "x")), WriteOutcome::Updated(now) if now == id));
    let rel = b.rel(t);
    let s = &mut b.kit.session;
    let found = s.store().fetch_latest(s, &rel, &id).unwrap().unwrap();
    assert_eq!(found.row.0, row(3, "a"));
    assert!(s.store().fetch(s, &rel, &old.id).unwrap().is_none());
    // The key it left can be taken, and the one it has cannot.
    done(b.insert(t, row(1, "new")));
    let pk = b.rel(t).indexes[0];
    let taken = b.insert(t, row(3, "c"));
    assert!(matches!(taken, WriteOutcome::Duplicate { index, .. } if index == pk));
    let other = b.all(t).into_iter().find(|r| r.row.0 == row(5, "b")).unwrap();
    let taken = b.update(t, &other.id, row(3, "b"));
    assert!(matches!(taken, WriteOutcome::Duplicate { index, .. } if index == pk));
    b.commit();
    assert_eq!(a.firsts(t, ScanSpec::default()), [1, 3, 5]);
}

#[test]
fn each_conflict_has_its_answer() {
    let (mut a, mut b, t) = two(&["id"], false);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    let rows = b.all(t);
    let [one, two] = rows.as_slice() else { panic!("two rows") };
    a.begin();
    let new = done(a.update(t, &one.id, row(1, "x")));
    assert!(matches!(a.update(t, &one.id, row(1, "y")), WriteOutcome::SelfModified));
    assert!(matches!(a.delete(t, &one.id), WriteOutcome::SelfModified));
    done(a.delete(t, &two.id));
    assert!(matches!(a.delete(t, &two.id), WriteOutcome::SelfModified));
    b.begin();
    let rel = b.rel(t);
    let s = &mut b.kit.session;
    let store = s.store();
    let outcome = store.delete(s, &rel, &one.id, WaitPolicy::Skip).unwrap();
    assert!(matches!(outcome, WriteOutcome::WouldBlock));
    // Others can still hold the key of a row whose key does not change.
    let shared = store.lock(s, &rel, &one.id, RowLock::KeyShare, WaitPolicy::Error).unwrap();
    assert!(matches!(shared, WriteOutcome::Done(_)));
    let held = store.lock(s, &rel, &one.id, RowLock::Share, WaitPolicy::Error).unwrap();
    assert!(matches!(held, WriteOutcome::WouldBlock));
    let gone = store.lock(s, &rel, &two.id, RowLock::KeyShare, WaitPolicy::Error).unwrap();
    assert!(matches!(gone, WriteOutcome::WouldBlock));
    // It waits, and the other one commits.
    let first = a.ranges.txn.get();
    b.ranges.kv.on_wait(move |kv, txn| {
        assert_eq!(txn, first);
        kv.commit(txn);
    });
    assert!(matches!(b.update(t, &one.id, row(1, "z")), WriteOutcome::Updated(id) if id == new));
    assert!(matches!(b.delete(t, &two.id), WriteOutcome::Deleted));
    done(b.update(t, &new, row(1, "z")));
    b.commit();
    assert_eq!(b.all(t)[0].row.0, row(1, "z"));
}

/// The index of a key `WITHOUT OVERLAPS` or `DEFERRABLE` does not stop a repeated value with its entries, and it is a key.
#[test]
fn who_holds_the_key_of_a_row_stops_a_change_of_any_of_its_keys() {
    for excludes in [true, false] {
        let (mut a, mut b, t) = two(&["id"], false);
        let index = a.kit.index(t, "t_other", &[2], true);
        if excludes {
            // `text_ops` and its `=`.
            a.exclude(t, index, (Oid(3126), Oid(98)), true);
        } else {
            let later = [(pg_index::INDIMMEDIATE, false.into())];
            a.change(pg_index::INDEX_RELATION_ID, index, &later);
        }
        a.rows(t, vec![row(1, "a")]);
        let one = b.all(t).remove(0);
        b.begin();
        let rel = b.rel(t);
        let s = &mut b.kit.session;
        let held = s.store().lock(s, &rel, &one.id, RowLock::KeyShare, WaitPolicy::Error).unwrap();
        assert!(matches!(held, WriteOutcome::Done(_)));
        a.begin();
        let rel = a.rel(t);
        let s = &mut a.kit.session;
        let changed = Row(row(1, "b"));
        let outcome = s.store().update(s, &rel, &one.id, &changed, WaitPolicy::Skip).unwrap();
        assert!(matches!(outcome, WriteOutcome::WouldBlock), "{excludes}: {outcome:?}");
    }
}

#[test]
fn who_finds_a_row_that_went_to_another_partition_is_told_so() {
    let (mut a, mut b, t) = two(&["id"], true);
    a.rows(t, vec![row(1, "a")]);
    let one = b.all(t).remove(0);
    let rel = a.rel(t);
    a.begin();
    let s = &mut a.kit.session;
    done(s.store().move_away(s, &rel, &one.id, WaitPolicy::Block).unwrap());
    a.commit();
    assert!(b.all(t).is_empty());
    b.begin();
    assert!(matches!(b.update(t, &one.id, row(1, "b")), WriteOutcome::MovedAway));
    assert!(matches!(b.delete(t, &one.id), WriteOutcome::MovedAway));
    let rel = b.rel(t);
    let s = &mut b.kit.session;
    let held = s.store().lock(s, &rel, &one.id, RowLock::KeyShare, WaitPolicy::Block).unwrap();
    assert!(matches!(held, WriteOutcome::MovedAway));
    // Its keys are free.
    done(b.insert(t, row(1, "a")));
    b.commit();
    assert_eq!(a.firsts(t, ScanSpec::default()), [1]);
}

#[test]
fn the_key_of_a_row_is_locked_whatever_happened_to_the_rest_of_it() {
    let (mut a, mut b, t) = two(&["id"], false);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    b.begin();
    b.ranges.held.set(Some(b.ranges.kv.now()));
    let rows = b.all(t);
    let [one, two] = rows.as_slice() else { panic!("two rows") };
    a.begin();
    let changed = done(a.update(t, &one.id, row(1, "x")));
    done(a.update(t, &two.id, row(3, "b")));
    a.commit();
    a.begin();
    let last = done(a.update(t, &changed, row(1, "y")));
    a.commit();
    let rel = b.rel(t);
    let s = &mut b.kit.session;
    let store = s.store();
    let mut lock = |id: &RowId, lock| store.lock(s, &rel, id, lock, WaitPolicy::Error).unwrap();
    // The row is given as it was read, and it is the last version that nobody can delete now.
    let held = lock(&one.id, RowLock::KeyShare);
    assert!(matches!(held, WriteOutcome::Done(id) if id == one.id));
    let moved = lock(&two.id, RowLock::KeyShare);
    assert!(matches!(moved, WriteOutcome::Updated(id) if id != two.id));
    let stronger = lock(&one.id, RowLock::Share);
    assert!(matches!(stronger, WriteOutcome::Updated(id) if id == last));
    a.begin();
    let rel = a.rel(t);
    let s = &mut a.kit.session;
    let gone = s.store().delete(s, &rel, &last, WaitPolicy::Skip).unwrap();
    assert!(matches!(gone, WriteOutcome::WouldBlock));
}

#[test]
fn a_writer_of_the_same_key_is_waited_for() {
    let (mut a, mut b, t) = two(&["id"], true);
    a.begin();
    done(a.insert(t, row(1, "a")));
    b.begin();
    b.ranges.kv.on_wait(|kv, txn| kv.rollback(txn, 0));
    done(b.insert(t, row(2, "a")));
    b.commit();
    assert_eq!(b.firsts(t, ScanSpec::default()), [2]);
}

#[test]
fn an_arbiter_is_looked_at_first() {
    let (mut a, _, t) = two(&["id"], true);
    let indexes = a.rel(t).indexes.clone();
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    a.begin();
    let rel = a.rel(t);
    let s = &mut a.kit.session;
    for arbiter in indexes {
        let both = teseladb_rel_core::Row(row(1, "b"));
        let outcome = s.store().insert(s, &rel, &both, Some(&[arbiter])).unwrap();
        assert!(matches!(outcome, WriteOutcome::Duplicate { index, .. } if index == arbiter));
    }
}

#[test]
fn a_large_value_goes_and_comes_with_its_row() {
    let (mut a, _, t) = two(&[], false);
    let mut seed = 7u64;
    let mut noise = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        b'a' + (seed >> 40) as u8 % 26
    };
    let large: Vec<u8> = (0..300_000).map(|_| noise()).collect();
    let row = |v: Datum| vec![Some(1.into()), Some(v)];
    a.rows(t, vec![row(large.clone().into())]);
    assert_eq!(a.all(t)[0].row.0, row(large.clone().into()));
    let keys = |a: &mut Db| a.ranges.kv.dump(&Span::prefix(vec![6])).len();
    assert!(keys(&mut a) >= 4);
    let id = a.all(t)[0].id.clone();
    a.begin();
    let id = done(a.update(t, &id, row("small".into())));
    a.commit();
    assert_eq!((keys(&mut a), a.all(t)[0].row.0.clone()), (1, row("small".into())));
    a.begin();
    done(a.delete(t, &id));
    a.commit();
    assert_eq!(keys(&mut a), 0);
}

#[test]
fn a_ctid_has_two_parts() {
    assert_eq!((ctid(0), ctid(65_534), ctid(65_535)), ((0, 1), (0, 65_535), (1, 1)));
    let (mut a, mut b, t) = two(&[], false);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    b.rows(t, vec![row(3, "c")]);
    let places: Vec<_> = a.all(t).iter().map(|r| r.ctid).collect();
    assert_eq!(places, [(0, 1), (0, 2), (0, 33)]);
}

#[test]
fn a_database_that_goes_leaves_its_keys_to_the_sweep() {
    use crate::maintenance::{database_note, database_span, sweep_databases};
    let (mut a, _, t) = two(&["id"], false);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    let kv: crate::kv::KvHandle = std::rc::Rc::new(std::cell::RefCell::new(a.ranges.kv.clone()));
    let note = |txn: u64| {
        let (key, value) = database_note(5, 100);
        let at = ReadAt { txn, mark: a.ranges.kv.now(), ..ReadAt::default() };
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.put(key, value);
        assert!(matches!(kv.borrow_mut().write(batch).unwrap(), KvWrite::Done(_)));
    };
    let sweep = |before: i64| {
        let txn = a.ranges.kv.begin();
        let at = ReadAt { txn, mark: a.ranges.kv.now(), ..ReadAt::default() };
        let freed = sweep_databases(&kv, at, before).unwrap();
        a.ranges.kv.commit(txn);
        freed
    };
    let left = || a.ranges.kv.dump(&database_span(5)).len();
    assert!(left() > 0);
    // One that is not committed is of nobody else.
    let txn = a.ranges.kv.begin();
    note(txn);
    assert_eq!(sweep(1_000), 0);
    a.ranges.kv.commit(txn);
    assert_eq!((sweep(100), left() > 0), (0, true));
    assert_eq!((sweep(101), left()), (1, 0));
    assert_eq!(sweep(101), 0);
}

#[test]
fn emptying_and_dropping_leave_the_keys_to_the_sweep() {
    let (mut a, _, t) = two(&["id"], true);
    a.rows(t, vec![row(1, "a"), row(2, "b")]);
    let handle = |a: &Db| -> crate::kv::KvHandle {
        std::rc::Rc::new(std::cell::RefCell::new(a.ranges.kv.clone()))
    };
    let now = |a: &Db| ReadAt { mark: a.ranges.kv.now(), ..ReadAt::default() };
    a.begin();
    let rel = a.rel(t);
    let s = &mut a.kit.session;
    s.store().truncate(s, &rel).unwrap();
    a.next();
    assert!(a.all(t).is_empty());
    done(a.insert(t, row(7, "a")));
    a.commit();
    let before = a.ranges.kv.dump(&Span::prefix(vec![6])).len();
    let (kv, at) = (handle(&a), now(&a));
    assert_eq!(crate::maintenance::sweep(&kv, 5, at).unwrap(), 1);
    // Two rows with an entry each, the layout and the note.
    assert_eq!(a.ranges.kv.dump(&Span::prefix(vec![6])).len(), before - 6);
    assert_eq!(a.firsts(t, ScanSpec::default()), [7]);
    let taken = {
        a.begin();
        a.insert(t, row(7, "z"))
    };
    assert!(matches!(taken, WriteOutcome::Duplicate { .. }));
    let index = a.rel(t).indexes[1];
    for oid in [index, t] {
        let rel = a.rel(oid);
        let s = &mut a.kit.session;
        teseladb_rel_core::Store::drop(&*s.store(), s, &rel).unwrap();
    }
    a.commit();
    let (kv, at) = (handle(&a), now(&a));
    assert_eq!(crate::maintenance::sweep(&kv, 5, at).unwrap(), 2);
    assert!(a.ranges.kv.dump(&Span::prefix(vec![6])).is_empty());
}

/// A session that changes a few rows and goes would take them with it, and with many of them the statistics never grew old.
#[test]
fn the_changes_of_many_short_sessions_are_told_together() {
    use super::numbers::Changed;
    let space = |table| teseladb_keys::rel::TableSpace { database: 1, table };
    let changed = Changed::default();
    let told = |table, sessions: u64| -> u64 {
        (0..sessions).filter_map(|_| changed.count(space(table), 1)).sum()
    };
    let small = told(1, 60);
    assert!((53..=60).contains(&small), "{small}");
    // One in sixteen of those that were told may wait, and the ranges are written less and less often.
    let writes = (0..100_000).filter(|_| changed.count(space(2), 1).is_some()).count();
    assert!((60..200).contains(&writes), "{writes}");
    assert_eq!(changed.count(space(3), 5_000), Some(5_000));
}
