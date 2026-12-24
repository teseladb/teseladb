use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::{F_BERNOULLI, F_SYSTEM};
use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID, INT8OID, NUMERICOID, OIDOID, TEXTOID};
use teseladb_rel_core::ids::{pg_am, pg_class, pg_proc};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{Direction, RowScan, SampleSpec, ScanKey, ScanSpec};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Datum, Oid, Session, states};

use crate::kv::memory::MemoryKv;
use crate::store::RelStore;
use crate::table::Index;
use crate::testing::{Db, backward, by, condition};

/// `id` from 1 to 40, `tens` its ten or null in the last one, and a text.
fn table(key: &[&str]) -> (Db, Oid) {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&[("id", INT4OID), ("tens", INT4OID), ("name", TEXTOID)], key);
    let row = |i: i32| {
        let tens = (i < 40).then(|| Datum::from(i / 10));
        vec![Some(i.into()), tens, Some(format!("n{i:03}").into())]
    };
    db.rows(t, (1..=40).rev().map(row).collect());
    (db, t)
}

fn int(column: i16, strategy: u16, n: i32) -> ScanKey {
    condition(column, strategy, INT4OID, Some(n.into()))
}

#[test]
fn every_strategy_gives_its_rows() {
    let (mut db, t) = table(&["id"]);
    let secondary = db.index(t, "t_id", &[1], false);
    let pk = db.rel(t).indexes[0];
    for index in [pk, secondary] {
        let cases: [(Vec<ScanKey>, Vec<i32>); 8] = [
            (vec![int(1, 1, 3)], vec![1, 2]),
            (vec![int(1, 2, 3)], vec![1, 2, 3]),
            (vec![int(1, 3, 3)], vec![3]),
            (vec![int(1, 4, 39)], vec![39, 40]),
            (vec![int(1, 5, 39)], vec![40]),
            (vec![int(1, 5, 7), int(1, 1, 10), int(1, 2, 20)], vec![8, 9]),
            (vec![int(1, 3, 3), int(1, 3, 4)], vec![]),
            (vec![int(1, 5, 9), int(1, 1, 4)], vec![]),
        ];
        for (keys, wanted) in cases {
            assert_eq!(db.firsts(t, by(index, keys.clone())), wanted, "{keys:?}");
            let mut turned = db.firsts(t, backward(by(index, keys.clone())));
            turned.reverse();
            assert_eq!(turned, wanted, "{keys:?}");
        }
        // A right side of another type of the family.
        let wide = condition(1, 3, INT8OID, Some(5i64.into()));
        assert_eq!(db.firsts(t, by(index, vec![wide])), [5]);
    }
}

#[test]
fn several_columns_narrow_one_after_another() {
    let (mut db, t) = table(&["id"]);
    let index = db.index(t, "t_tens", &[2, 1], false);
    let keys = vec![int(1, 3, 2), int(2, 4, 28)];
    assert_eq!(db.firsts(t, by(index, keys)), [28, 29]);
    // The second column does not narrow what the first leaves, but it counts.
    let keys = vec![int(1, 4, 2), int(2, 3, 25)];
    assert_eq!(db.firsts(t, by(index, keys)), [25]);
    let null = |strategy| condition(1, strategy, INT4OID, None);
    assert_eq!(db.firsts(t, by(index, vec![null(0)])), [40]);
    let present = db.firsts(t, by(index, vec![null(1), int(2, 4, 38)]));
    assert_eq!(present, [38, 39]);
    // The nulls come last, and in no comparison.
    assert_eq!(db.firsts(t, by(index, vec![])).last(), Some(&40));
    assert_eq!(db.firsts(t, by(index, vec![int(1, 4, 3)])).len(), 10);
}

#[test]
fn any_of_an_array_comes_in_order_and_once() {
    let (mut db, t) = table(&["id"]);
    let pk = db.rel(t).indexes[0];
    let layout = ElementLayout::builtin(INT4OID).unwrap();
    let values = [9, 3, 9, 77, 5].map(|n| Some(Datum::from(n))).to_vec();
    let array = Array::vector(INT4OID, [values, vec![None]].concat()).to_datum(layout).unwrap();
    let key = ScanKey { any_of: true, ..condition(1, 3, INT4OID, Some(array.clone())) };
    assert_eq!(db.firsts(t, by(pk, vec![key.clone()])), [3, 5, 9]);
    assert_eq!(db.firsts(t, backward(by(pk, vec![key]))), [9, 5, 3]);
    // With another strategy it is a filter.
    let key = ScanKey { any_of: true, ..condition(1, 1, INT4OID, Some(array)) };
    assert_eq!(db.firsts(t, by(pk, vec![key])).len(), 40);
}

#[test]
fn a_scan_turns_back_where_it_is() {
    let (mut db, t) = table(&["id"]);
    let index = db.index(t, "t_id", &[1], false);
    let rel = db.rel(t);
    for spec in [ScanSpec::default(), by(index, vec![]), by(index, vec![int(1, 2, 12)])] {
        let last = if spec.keys.is_empty() { 40 } else { 12 };
        let s = &mut db.kit.session;
        let mut scan = s.store().scan(s, &rel, spec).unwrap();
        let mut go = |direction, count: usize| -> Vec<i32> {
            let next = |_| scan.next(s, direction).unwrap();
            let rows = (0..count).map_while(next);
            rows.map(|r| r.row.need(1).unwrap().as_i32().unwrap()).collect()
        };
        assert!(go(Direction::Backward, 1).is_empty());
        assert_eq!(go(Direction::Forward, 10), (1..=10).collect::<Vec<_>>());
        assert_eq!(go(Direction::Backward, 3), [9, 8, 7]);
        assert_eq!(go(Direction::Forward, 2), [8, 9]);
        assert_eq!(go(Direction::Forward, 90).last(), Some(&last));
        assert_eq!(go(Direction::Backward, 90), (1..=last).rev().collect::<Vec<_>>());
        assert_eq!(go(Direction::Forward, 1), [1]);
        scan.rescan(s, None).unwrap();
        assert!(scan.next(s, Direction::Forward).unwrap().is_some());
    }
}

/// Turning back gives the row before the last one given, and after an end, the one at that end (`RowScan::next`).
#[test]
fn every_scan_turns_back_as_a_list_does() {
    use Direction::{Backward, Forward};
    let (mut db, t) = table(&["id"]);
    let index = db.index(t, "t_id", &[1], false);
    let hash = db.kit.index(t, "t_hash", &[2], false);
    let method = [(pg_class::RELAM, pg_am::HASH_AM_OID.into())];
    db.change(pg_class::RELATION_RELATION_ID, hash, &method);
    db.begin();
    db.build(t, hash).unwrap();
    db.commit();
    let filter = ScanKey {
        any_of: true,
        ..condition(1, 1, INT4OID, Some(teseladb_rel_testkit::vector(INT4OID, &[5, 13])))
    };
    let covered =
        ScanSpec { index_only: true, columns: Some(vec![1]), ..by(index, vec![int(1, 4, 9)]) };
    let specs = [
        ScanSpec::default(),
        by(index, vec![]),
        by(index, vec![int(1, 5, 30)]),
        by(index, vec![filter]),
        by(hash, vec![int(1, 1, 2)]),
        by(index, vec![int(1, 5, 90)]),
        covered,
    ];
    let rel = db.rel(t);
    for spec in specs {
        let rows = db.firsts(t, spec.clone());
        for start in [Forward, Backward] {
            let spec = ScanSpec { direction: start, ..spec.clone() };
            let s = &mut db.kit.session;
            let mut scan = s.store().scan(s, &rel, spec.clone()).unwrap();
            turns_as_a_list(s, scan.as_mut(), &rows, start, &format!("{start:?}, {spec:?}"));
        }
    }
}

/// Goes back and forth in a scan that gives some rows, which started in a direction.
fn turns_as_a_list(
    s: &mut Session,
    scan: &mut dyn RowScan,
    rows: &[i32],
    start: Direction,
    what: &str,
) {
    use Direction::{Backward, Forward};
    let steps = [(Backward, 1), (Forward, 9), (Backward, 3), (Forward, 2), (Backward, 60)];
    let steps = [&steps[..], &[(Forward, 1), (Backward, 1), (Forward, 70), (Backward, 2)]].concat();
    let mut at = if start == Forward { 0 } else { rows.len() + 1 };
    for (step, (direction, count)) in steps.iter().enumerate() {
        for _ in 0..*count {
            at = match direction {
                Forward => (at + 1).min(rows.len() + 1),
                Backward => at.saturating_sub(1),
            };
            let wanted = at.checked_sub(1).and_then(|i| rows.get(i)).copied();
            let found = scan.next(s, *direction).unwrap();
            let found = found.map(|r| r.row.need(1).unwrap().as_i32().unwrap());
            assert_eq!(found, wanted, "step {step}, {what}");
        }
    }
}

/// The rows of a scan, read by the store.
fn read(db: &mut Db, table: Oid, spec: &ScanSpec, part: Option<(u32, u32)>) -> Option<Vec<i32>> {
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    let mut scan = match part {
        None => s.store().scan(s, &rel, spec.clone()).unwrap(),
        Some(part) => s.store().scan_part(s, &rel, spec, part).unwrap()?,
    };
    let mut rows = Vec::new();
    while let Some(row) = scan.next(s, spec.direction).unwrap() {
        rows.push(row.row.need(1).unwrap().as_i32().unwrap());
    }
    // Again, it gives the same.
    scan.rescan(s, None).unwrap();
    let first = scan.next(s, spec.direction).unwrap();
    assert_eq!(first.map(|r| r.row.need(1).unwrap().as_i32().unwrap()), rows.first().copied());
    Some(rows)
}

/// Rows changed, deleted and moved to other keys, and those of a transaction in course.
fn changed(key: &[&str]) -> (Db, Oid) {
    let (mut db, t) = table(key);
    db.begin();
    for row in db.all(t) {
        let id = row.row.need(1).unwrap().as_i32().unwrap();
        let new = |id: i32| vec![Some(id.into()), Some((id % 5).into()), Some("new".into())];
        match id % 4 {
            0 => drop(db.delete(t, &row.id)),
            1 => drop(db.update(t, &row.id, new(id))),
            2 => drop(db.update(t, &row.id, new(id + 1000))),
            _ => {}
        }
    }
    db.commit();
    db.begin();
    db.insert(t, vec![Some(77.into()), None, None]);
    db.next();
    (db, t)
}

/// What a session that leaves out the rows of the others trusts: the order of the rows is that of their keys, so whoever
/// reads at the same snapshot finds the same ones in the same places.
#[test]
fn who_reads_at_the_same_snapshot_finds_the_rows_in_the_same_order() {
    for key in [&["id"][..], &[]] {
        let (mut db, t) = changed(key);
        let spec = ScanSpec::default();
        let rel = db.rel(t);
        let s = &mut db.kit.session;
        // Two scans at once, one of which goes in steps while the other one is read whole.
        let mut slow = s.store().scan(s, &rel, spec.clone()).unwrap();
        let mut rows = Vec::new();
        for _ in 0..5 {
            rows.push(slow.next(s, Direction::Forward).unwrap().unwrap().id);
        }
        let whole: Vec<_> = db.scan(t, spec).into_iter().map(|r| r.id).collect();
        let s = &mut db.kit.session;
        while let Some(row) = slow.next(s, Direction::Forward).unwrap() {
            rows.push(row.id);
        }
        assert_eq!(rows, whole);
        assert_eq!(rows.len(), 31);
    }
}

#[test]
fn the_parts_of_a_scan_are_the_whole_scan() {
    for key in [&["id"][..], &[]] {
        let (mut db, t) = changed(key);
        let index = db.index(t, "t_id", &[1], false);
        let tens = db.index(t, "t_tens", &[2, 1], false);
        for spec in [
            ScanSpec::default(),
            by(index, vec![]),
            by(index, vec![int(1, 4, 11)]),
            by(tens, vec![int(1, 3, 2)]),
            by(index, vec![int(1, 5, 5000)]),
            backward(by(index, vec![])),
        ] {
            let mut whole = read(&mut db, t, &spec, None).unwrap();
            whole.sort_unstable();
            for of in [1, 2, 3, 64] {
                let mut parts = Vec::new();
                for i in 0..of {
                    let part = read(&mut db, t, &spec, Some((i, of))).unwrap();
                    if spec.index == Some(index) {
                        let turned = spec.direction == Direction::Backward;
                        assert!(part.is_sorted_by(|a, b| (a > b) == turned), "{part:?}");
                    }
                    parts.extend(part);
                }
                parts.sort_unstable();
                assert_eq!(parts, whole, "{of} of {spec:?}");
            }
        }
        // All of them have something to read, also of the rows without a key of their own.
        let some = |i| !read(&mut db, t, &ScanSpec::default(), Some((i, 3))).unwrap().is_empty();
        assert!((0..3).all(some));
        assert_eq!(read(&mut db, t, &ScanSpec::default(), Some((3, 3))), None, "no such part");
    }
}

fn options(db: &mut Db, table: Oid, given: &[&str]) {
    let options = teseladb_rel_testkit::vector(TEXTOID, given);
    db.change(pg_class::RELATION_RELATION_ID, table, &[(pg_class::RELOPTIONS, options)]);
}

fn sample(db: &mut Db, table: Oid, method: Oid, percent: f32, seed: u32) -> Vec<i32> {
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    let spec = SampleSpec { args: vec![Some(percent.into())], seed, columns: Some(vec![1]) };
    let mut scan = s.store().sample(s, &rel, method, &spec).unwrap();
    let rows: Vec<_> = std::iter::from_fn(|| scan.next(s, Direction::Forward).unwrap()).collect();
    assert!(rows.iter().all(|r| r.row.0[1..].iter().all(Option::is_none)));
    let rows: Vec<i32> = rows.iter().map(|r| r.row.need(1).unwrap().as_i32().unwrap()).collect();
    let mut again = s.store().sample(s, &rel, method, &spec).unwrap();
    turns_as_a_list(s, again.as_mut(), &rows, Direction::Forward, "a sample");
    scan.rescan(s, None).unwrap();
    let first = scan.next(s, Direction::Forward).unwrap();
    assert_eq!(first.map(|r| r.row.need(1).unwrap().as_i32().unwrap()), rows.first().copied());
    rows
}

/// The seeds are those `hashfloat8` of the reference gives, and the rows, what it answers.
#[test]
fn a_sample_has_the_rows_the_reference_chooses() {
    const SEVEN: u32 = 1_602_089_962;
    const ONE_AND_A_HALF: u32 = 630_860_146;
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&[("id", INT4OID), ("name", TEXTOID)], &[]);
    options(&mut db, t, &["fillfactor=10"]);
    let row = |i: i32| vec![Some(i.into()), Some(i.to_string().repeat(200).as_str().into())];
    db.rows(t, (0..10).map(row).collect());
    db.begin();
    assert_eq!(sample(&mut db, t, F_SYSTEM, 50.0, 0), [3, 4, 5, 6, 7, 8]);
    assert!(sample(&mut db, t, F_SYSTEM, 100.0 / 11.0, 0).is_empty());
    assert_eq!(sample(&mut db, t, F_BERNOULLI, 50.0, 0), [4, 5, 6, 7, 8]);
    assert_eq!(sample(&mut db, t, F_BERNOULLI, 5.5, 0), [7]);
    assert_eq!(sample(&mut db, t, F_SYSTEM, 100.0, 9).len(), 10);
    assert!(sample(&mut db, t, F_BERNOULLI, 0.0, 9).is_empty());
    db.commit();

    let columns = [("i", INT4OID), ("b", TEXTOID), ("c", INT2OID), ("d", TEXTOID)];
    let t = db.table(&columns, &[]);
    options(&mut db, t, &["fillfactor=60"]);
    let row = |i: i32| {
        let wide = (i > 40).then(|| "x".repeat(60 + i as usize).as_str().into());
        vec![Some(i.into()), wide, Some((i as i16).into()), Some(format!("y{i}").as_str().into())]
    };
    db.rows(t, (1..=300).map(row).collect());
    db.begin();
    let pages: Vec<i32> = (88..=168).chain(217..=230).collect();
    assert_eq!(sample(&mut db, t, F_SYSTEM, 30.0, SEVEN), pages);
    let some = [26, 56, 100, 109, 159, 160, 188];
    assert_eq!(sample(&mut db, t, F_BERNOULLI, 4.0, ONE_AND_A_HALF), some);
    let some = [20, 52, 68, 84, 86, 89, 114, 126, 130, 134, 159, 202, 219, 244, 290, 294];
    assert_eq!(sample(&mut db, t, F_BERNOULLI, 4.0, 0), some);
}

#[test]
fn several_primary_keys_give_their_rows_at_once() {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&[("a", INT4OID), ("b", TEXTOID), ("c", INT4OID)], &["b", "a"]);
    let row =
        |i: i32| vec![Some(i.into()), Some(format!("k{}", i % 3).into()), Some((i * 2).into())];
    db.rows(t, (0..20).map(row).collect());
    db.begin();
    let rel = db.rel(t);
    let of = |i: &i32, b: &str| -> Vec<Datum> {
        let (a, b): (Datum, Datum) = ((*i).into(), b.into());
        rel.primary_key.iter().map(|c| if *c == 1 { a.clone() } else { b.clone() }).collect()
    };
    let keys = [of(&7, "k1"), of(&7, "k2"), of(&3, "k0"), of(&7, "k1")];
    let s = &mut db.kit.session;
    let store = s.store();
    let rows = store.fetch_keys(s, &rel, &keys, Some(&[3])).unwrap().unwrap();
    let found: Vec<_> = rows.iter().map(|r| r.as_ref().map(|r| r.row.get(3).cloned())).collect();
    let is = |n: i32| Some(Some(n.into()));
    assert_eq!(found, [is(14), None, is(6), is(14)]);
    assert!(store.fetch_keys(s, &rel, &[vec![1.into()]], None).is_err());
    // Without a primary key there is no such row.
    db.commit();
    let (mut db, t) = table(&[]);
    let rel = db.rel(t);
    db.begin();
    let s = &mut db.kit.session;
    assert!(s.store().fetch_keys(s, &rel, &[], None).unwrap().is_none());
}

#[test]
fn a_percentage_out_of_its_bounds_is_refused() {
    let (mut db, t) = table(&["id"]);
    let rel = db.rel(t);
    let s = &mut db.kit.session;
    for wrong in [-1.0f32, 200.0, f32::NAN] {
        let spec = SampleSpec { args: vec![Some(wrong.into())], ..SampleSpec::default() };
        let error = s.store().sample(s, &rel, F_BERNOULLI, &spec).err().unwrap();
        assert_eq!(error.message, "sample percentage must be between 0 and 100");
        assert_eq!(error.code, states::INVALID_TABLESAMPLE_ARGUMENT);
    }
}

#[test]
fn only_the_columns_asked_for_are_read() {
    let (mut db, t) = table(&["id"]);
    let index = db.index(t, "t_tens", &[2, 3], false);
    let columns = Some(vec![3]);
    let spec = ScanSpec { columns: columns.clone(), ..by(index, vec![int(1, 5, 2)]) };
    let rows = db.scan(t, spec.clone());
    assert_eq!(rows[0].row.0, [None, None, Some("n030".into())]);
    // The entry has them all: the table is not read.
    let rows = db.scan(t, ScanSpec { index_only: true, ..spec });
    assert_eq!(rows[0].row.get(3), Some(&"n030".into()));
    assert_eq!((rows.len(), rows[0].xmin), (10, 0));
    // One it does not have.
    let spec = ScanSpec { columns: Some(vec![1]), index_only: true, ..by(index, vec![]) };
    assert_ne!(db.scan(t, spec)[0].xmin, 0);
}

#[test]
fn an_entry_keeps_what_its_key_does_not_give_back() {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.table(&[("id", INT4OID), ("n", NUMERICOID)], &["id"]);
    let index = db.index(t, "t_n", &[2, 1], false);
    // 1.50 and 1.5 are the same value with different digits.
    let long: Datum = [0x8100u16, 1, 5000].map(u16::to_le_bytes).concat().into();
    db.rows(t, vec![vec![Some(1.into()), Some(long.clone())]]);
    let spec = ScanSpec { columns: Some(vec![1, 2]), index_only: true, ..by(index, vec![]) };
    assert_eq!(db.scan(t, spec)[0].row.0, [Some(1.into()), Some(long)]);
}

#[test]
fn an_index_of_a_catalog_covers_what_its_key_gives_back() {
    let mut db = Db::new(&MemoryKv::new());
    let rel = db.rel(pg_proc::PROCEDURE_RELATION_ID);
    let s = &mut db.kit.session;
    let reader = RelStore::of(s).unwrap().reader(s, &rel, None).unwrap();
    let columns = [pg_proc::PRONAME, pg_proc::PROARGTYPES, pg_proc::PRONAMESPACE];
    let has = |i: &&Rc<Index>| i.info.columns[..] == columns;
    let index = reader.table.indexes.iter().find(has).unwrap();
    // The key of a list of types is not read back, nor what goes after it.
    assert!(index.covers(&columns[..1]));
    assert!(!index.covers(&columns[1..2]) && !index.covers(&columns[2..]));
}

#[test]
fn a_condition_on_a_column_an_entry_does_not_give_reads_the_row() {
    let mut db = Db::new(&MemoryKv::new());
    let t = db.rel(pg_proc::PROCEDURE_RELATION_ID);
    let columns = [pg_proc::PRONAME, pg_proc::PROARGTYPES, pg_proc::PRONAMESPACE];
    let layout = ElementLayout::builtin(OIDOID).unwrap();
    let types = Array::vector(OIDOID, vec![Some(OIDOID.into())]).to_datum(layout).unwrap();
    let row: Vec<Option<Datum>> = (1i16..)
        .zip(t.desc.attributes.iter())
        .map(|(n, _)| match n {
            pg_proc::OID => Some(Oid(50_000).into()),
            pg_proc::PRONAME => Some("f".into()),
            pg_proc::PROARGTYPES => Some(types.clone()),
            pg_proc::PRONAMESPACE => Some(Oid(11).into()),
            _ => None,
        })
        .collect();
    db.rows(t.oid, vec![row]);
    let has = |i: &&Rc<Index>| i.info.columns[..] == columns;
    let s = &mut db.kit.session;
    let reader = RelStore::of(s).unwrap().reader(s, &t, None).unwrap();
    let index = reader.table.indexes.iter().find(has).unwrap().oid;
    let of = |namespace: u32| condition(3, 3, OIDOID, Some(Oid(namespace).into()));
    for asked in [vec![], vec![pg_proc::PRONAME]] {
        let spec = |namespace| ScanSpec {
            columns: Some(asked.clone()),
            index_only: true,
            ..by(index, vec![of(namespace)])
        };
        assert_eq!(db.scan(t.oid, spec(11)).len(), 1);
        assert_eq!(db.scan(t.oid, spec(12)).len(), 0);
    }
}

#[test]
fn a_table_is_laid_out_again_by_a_new_key() {
    let (mut db, t) = table(&[]);
    let named = db.index(t, "t_name", &[3], true);
    assert_eq!(db.firsts(t, ScanSpec::default())[..2], [40, 39]);
    // As if the index were that of the primary key.
    let by_id = db.kit.index(t, "t_pkey", &[1], true);
    let (table, index) = (db.rel(t), db.rel(by_id));
    let mut info = (**index.index.as_ref().unwrap()).clone();
    info.primary = true;
    let index =
        teseladb_rel_core::Relation { index: Some(std::rc::Rc::new(info)), ..(*index).clone() };
    db.begin();
    let s = &mut db.kit.session;
    s.store().build_index(s, &table, &std::rc::Rc::new(index)).unwrap();
    db.next();
    assert_eq!(db.firsts(t, ScanSpec::default())[..3], [1, 2, 3]);
    assert_eq!(db.firsts(t, by(named, vec![]))[..3], [1, 2, 3]);
    db.commit();
    assert_eq!(db.firsts(t, by(by_id, vec![int(1, 3, 17)])), [17]);
    let rows = db.scan(t, by(named, vec![]));
    assert_eq!(rows[0].ctid, (0, 40));
}

#[test]
fn a_repeated_value_stops_a_unique_index() {
    let (mut db, t) = table(&["id"]);
    let index = db.kit.index(t, "t_tens", &[2], true);
    db.begin();
    let error = db.build(t, index).unwrap_err();
    assert_eq!(error.code, teseladb_rel_core::states::UNIQUE_VIOLATION);
    assert!(error.message.contains("\"t_tens\""));
    db.rollback();
}

#[test]
fn a_session_counts_the_blocks_it_reads_and_changes() {
    let (mut db, t) = table(&["id"]);
    let used = |db: &mut Db| std::mem::take(db.kit.session.slot::<Usage>()).shared;
    used(&mut db);
    db.scan(t, ScanSpec::default());
    let read = used(&mut db);
    assert!(read.hit > 0 && read.dirtied == 0, "{read:?}");
    db.rows(t, vec![vec![Some(900.into()), Some(1.into()), Some("n".into())]]);
    assert!(used(&mut db).dirtied > 0);
}
