use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{BOXOID, FLOAT8OID, INT4OID, INT8OID, OIDOID, TEXTOID};
use teseladb_rel_core::ids::{pg_am, pg_attribute, pg_class, pg_index, pg_opclass, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{ScanKey, ScanSpec, WriteOutcome};
use teseladb_rel_core::{Datum, FnTable, Oid, SqlError, SqlResult, functions as f, states};

use super::build::{Merged, merge};
use super::scan::BrinScan;
use super::{LOOSE, RUN, Shape, prefix};
use crate::heap::Reader;
use crate::index::geometry::Rect;
use crate::index::gist::tests::{OPERATORS, Random, functions as boxes, sorted};
use crate::kv::memory::MemoryKv;
use crate::kv::{ScanOpts, Span};
use crate::store::RelStore;
use crate::table::Index;
use crate::testing::{Db, by, condition};

const MINMAX: &str = "int4_minmax_ops";
const MULTI: &str = "int4_minmax_multi_ops";
const BLOOM: &str = "int4_bloom_ops";

/// `<`, `<=`, `=`, `>=` and `>` of `integer`.
const INTEGERS: [(u16, Oid); 5] =
    [(1, f::F_INT4LT), (2, f::F_INT4LE), (3, f::F_INT4EQ), (4, f::F_INT4GE), (5, f::F_INT4GT)];

fn functions() -> FnTable {
    let mut table = boxes();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    table.add(&[("boxes_bound_box", |_, c| {
        let (a, b) = (Rect::read(c.arg(0)?)?, Rect::read(c.arg(1)?)?);
        Ok(Some(a.with(&b).datum()))
    })]);
    table
}

fn texts(options: &[&str]) -> Datum {
    let layout = ElementLayout::builtin(TEXTOID).unwrap();
    let values = options.iter().map(|o| Some(Datum::text(o))).collect();
    Array::vector(TEXTOID, values).to_datum(layout).unwrap()
}

/// The classes of the columns of an index by their name, each with its options.
type Classes<'a> = &'a [(&'a str, &'a [&'a str])];

/// Makes a BRIN index of a page by run, whose runs have 64 rows.
fn brin(db: &mut Db, table: Oid, columns: &[i16], classes: Classes<'_>) -> SqlResult<Oid> {
    brin_where(db, table, columns, classes, &[])
}

fn brin_where(
    db: &mut Db,
    table: Oid,
    columns: &[i16],
    classes: Classes<'_>,
    changes: &[(i16, Datum)],
) -> SqlResult<Oid> {
    let name = format!("b_{}", db.rel(table).indexes.len());
    let index = db.kit.index(table, &name, columns, false);
    let row = [
        (pg_class::RELAM, pg_am::BRIN_AM_OID.into()),
        (pg_class::RELOPTIONS, texts(&["pages_per_range=1"])),
    ];
    db.change(pg_class::RELATION_RELATION_ID, index, &row);
    let desc = db.rel(table).desc.clone();
    let s = &mut db.kit.session;
    let mut found = Vec::new();
    for (i, (name, options)) in classes.iter().enumerate() {
        let method = pg_am::BRIN_AM_OID.into();
        let filter =
            [(pg_opclass::OPCMETHOD, method), (pg_opclass::OPCNAME, Datum::bytes(name.as_bytes()))];
        let class = s.catalog().scan(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &filter)?;
        let kept = class[0].oid(pg_opclass::OPCKEYTYPE)?;
        let column = desc.attribute(columns[i]).unwrap().type_oid;
        found.push(Some(class[0].oid(1)?.into()));
        let number = (i as i16 + 1).into();
        let filter = [(pg_attribute::ATTRELID, index.into()), (pg_attribute::ATTNUM, number)];
        let rows = s.catalog().scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &filter)?;
        let kept = if kept.is_valid() { kept } else { column };
        let row = rows[0].with(pg_attribute::ATTTYPID, Some(kept.into()));
        let options = (!options.is_empty()).then(|| texts(options));
        let row = row.with(pg_attribute::ATTOPTIONS, options);
        s.catalog().update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row)?;
    }
    let layout = ElementLayout::builtin(OIDOID).unwrap();
    let classes = Array::vector(OIDOID, found).to_datum(layout)?;
    db.change(pg_index::INDEX_RELATION_ID, index, &[(pg_index::INDCLASS, classes)]);
    db.change(pg_index::INDEX_RELATION_ID, index, changes);
    db.begin();
    let built = db.build(table, index);
    if built.is_ok() {
        db.commit()
    } else {
        db.rollback()
    }
    built.map(|()| index)
}

fn reader(db: &mut Db, table: Oid, index: Oid) -> (Reader, Rc<Index>) {
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    let reader = RelStore::of(s).unwrap().reader(s, &rel, None).unwrap();
    let index = reader.table.indexes.iter().find(|i| i.oid == index).unwrap().clone();
    (reader, index)
}

fn count(db: &mut Db, table: Oid, index: Oid, kind: u8) -> usize {
    let (reader, index) = reader(db, table, index);
    let span = Span::prefix(prefix(reader.table.space, &index, kind));
    let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default()).unwrap();
    std::iter::from_fn(|| cursor.next().unwrap()).count()
}

/// How many runs a scan looks at and how many there are.
fn runs(db: &mut Db, (table, index): (Oid, Oid), keys: &[ScanKey]) -> (usize, usize) {
    let (reader, index) = reader(db, table, index);
    let s = &mut db.kit.session;
    let start = prefix(reader.table.space, &index, RUN);
    let mut cursor =
        reader.kv.borrow_mut().scan(Span::prefix(start.clone()), reader.at, ScanOpts::default());
    let cursor = cursor.as_mut().unwrap();
    let scan = BrinScan::new(s, reader.clone(), index, by(Oid(0), keys.to_vec())).unwrap();
    let (mut looked, mut all) = (0, 0);
    while let Some((key, value)) = cursor.next().unwrap() {
        let mut run = scan.shape.read(s, key[start.len()..].to_vec(), &value.bytes).unwrap();
        let conditions = scan.conditions().unwrap();
        looked += usize::from(scan.can_meet(s, &mut run, &conditions).unwrap());
        all += 1;
    }
    (looked, all)
}

fn merged(db: &mut Db, (table, index): (Oid, Oid), least: usize) -> Merged {
    db.begin();
    let (reader, index) = reader(db, table, index);
    let merged = merge(&mut db.kit.session, &reader, &index, least).unwrap();
    db.commit();
    merged
}

fn number(column: i16, (strategy, function): (u16, Oid), value: i32) -> ScanKey {
    ScanKey { function, ..condition(column, strategy, INT4OID, Some(value.into())) }
}

fn is_null(column: i16, null: bool) -> ScanKey {
    condition(column, u16::from(!null), Oid::INVALID, None)
}

type Values = Vec<(i32, Option<i32>)>;

fn row(id: i32, value: Option<i32>) -> Vec<Option<Datum>> {
    vec![Some(id.into()), value.map(Datum::from)]
}

/// A table of numbers that go up with some far from the others, and some nulls.
fn numbers(db: &mut Db, count: i32) -> (Oid, Values) {
    let mut random = Random(5);
    let table = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    let values: Values = (0..count)
        .map(|id| {
            let far = if random.below(50) == 0.0 { 5000 } else { 0 };
            let null = (id / 100) % 4 == 3 || random.below(40) == 0.0;
            (id, (!null).then(|| id / 4 + random.below(10) as i32 + far))
        })
        .collect();
    db.rows(table, values.iter().map(|(id, v)| row(*id, *v)).collect());
    (table, values)
}

fn meets(strategy: u16, value: i32, query: i32) -> bool {
    match strategy {
        1 => value < query,
        2 => value <= query,
        3 => value == query,
        4 => value >= query,
        _ => value > query,
    }
}

/// Every operator gives the rows that looking at them all gives.
fn check(db: &mut Db, (table, index): (Oid, Oid), values: &Values, equal: Option<u16>) {
    for query in [-1, 0, 7, 50, 133, 260, 5003, 5100, 9999] {
        for (strategy, function) in INTEGERS {
            let number = match equal {
                Some(_) if strategy != 3 => continue,
                Some(of_class) => of_class,
                None => strategy,
            };
            let key = self::number(1, (number, function), query);
            let found = sorted(db.firsts(table, by(index, vec![key])));
            let met = values.iter().filter(|(_, v)| v.is_some_and(|v| meets(strategy, v, query)));
            let met: Vec<i32> = met.map(|(id, _)| *id).collect();
            assert_eq!(found, met, "strategy {strategy} of {query}");
        }
    }
    for null in [true, false] {
        let found = sorted(db.firsts(table, by(index, vec![is_null(1, null)])));
        let met = values.iter().filter(|(_, v)| v.is_none() == null).map(|(id, _)| *id);
        assert_eq!(found, met.collect::<Vec<i32>>());
    }
    let all = sorted(db.firsts(table, by(index, Vec::new())));
    assert_eq!(all, values.iter().map(|(id, _)| *id).collect::<Vec<i32>>());
}

#[test]
fn each_class_of_numbers_finds_its_rows_while_they_change() {
    for (class, equal, few) in [(MINMAX, None, 20), (MULTI, None, 8), (BLOOM, Some(1), 8)] {
        let mut db = Db::with(&MemoryKv::new(), functions());
        let (table, mut values) = numbers(&mut db, 1000);
        let index = brin(&mut db, table, &[2], &[(class, &[])]).unwrap();
        assert_eq!(count(&mut db, table, index, RUN), 16);
        check(&mut db, (table, index), &values, equal);
        let key = number(1, (equal.unwrap_or(3), f::F_INT4EQ), 133);
        let (looked, all) = runs(&mut db, (table, index), &[key]);
        assert!(looked <= few, "{class} looks at {looked} runs of {all}");
        // Some rows change, some go and some come, also before and between the others.
        db.begin();
        for stored in db.all(table) {
            let id = stored.row.need(1).unwrap().as_i32().unwrap();
            let at = values.iter().position(|(i, _)| *i == id).unwrap();
            let done = match id % 11 {
                0 => {
                    values[at].1 = Some(id % 300);
                    db.update(table, &stored.id, row(id, values[at].1))
                }
                1 => {
                    values.remove(at);
                    db.delete(table, &stored.id)
                }
                _ => continue,
            };
            assert!(matches!(done, WriteOutcome::Done(_)));
        }
        db.commit();
        let new: Values = (-90..0).chain(1000..1200).map(|id| (id, Some(id % 270))).collect();
        db.rows(table, new.iter().map(|(id, v)| row(*id, *v)).collect());
        values.extend(new);
        values.sort_unstable();
        check(&mut db, (table, index), &values, equal);
        let loose = count(&mut db, table, index, LOOSE);
        assert_eq!(merged(&mut db, (table, index), 10_000), Merged::default());
        // The 90 before the others make two runs and, of the 200 after them, the last one there was takes some.
        assert_eq!(merged(&mut db, (table, index), 1), Merged { loose, made: 5 });
        assert_eq!(count(&mut db, table, index, LOOSE), 0);
        check(&mut db, (table, index), &values, equal);
    }
}

#[test]
fn a_run_that_grows_is_cut() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let table = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    db.rows(table, (0..64).map(|i| row(i * 10, Some(i))).collect());
    let index = brin(&mut db, table, &[2], &[(MINMAX, &[])]).unwrap();
    db.rows(table, (0..630).filter(|i| i % 10 != 0).map(|i| row(i, Some(i))).collect());
    assert_eq!(merged(&mut db, (table, index), 1), Merged { loose: 567, made: 9 });
    assert_eq!(count(&mut db, table, index, RUN), 10);
    let mut values: Values =
        (0..631).map(|i| (i, Some(if i % 10 == 0 { i / 10 } else { i }))).collect();
    check(&mut db, (table, index), &values, None);
    // The rows of a run that is cut can all have gone.
    db.begin();
    for stored in db.all(table) {
        if stored.row.need(1).unwrap().as_i32().unwrap() < 64 {
            db.delete(table, &stored.id);
        }
    }
    db.commit();
    values.retain(|(id, _)| *id >= 64);
    assert_eq!(count(&mut db, table, index, RUN), 10);
    check(&mut db, (table, index), &values, None);
}

#[test]
fn a_reader_from_before_a_merge_sees_its_rows() {
    let kv = MemoryKv::new();
    let mut db = Db::with(&kv, functions());
    let (table, values) = numbers(&mut db, 300);
    let index = brin(&mut db, table, &[2], &[(MINMAX, &[])]).unwrap();
    db.rows(table, vec![row(5000, Some(7))]);
    db.begin();
    let (old, of) = reader(&mut db, table, index);
    db.commit();
    db.rows(table, vec![row(5001, Some(7))]);
    assert_eq!(merged(&mut db, (table, index), 1).loose, 2);
    let s = &mut db.kit.session;
    let spec = by(index, vec![number(1, INTEGERS[2], 7)]);
    let mut scan = crate::scan::open(s, old, spec).unwrap();
    let mut found = Vec::new();
    while let Some(row) = scan.next(s, Default::default()).unwrap() {
        found.push(row.row.need(1).unwrap().as_i32().unwrap());
    }
    let met = values.iter().filter(|(_, v)| *v == Some(7)).map(|(id, _)| *id);
    assert_eq!(sorted(found), met.chain([5000]).collect::<Vec<i32>>());
    assert_eq!(of.oid, index);
}

#[test]
fn a_scan_starts_again_with_other_conditions() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let (table, values) = numbers(&mut db, 400);
    let index = brin(&mut db, table, &[2], &[(MINMAX, &[])]).unwrap();
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    // Only the first column is read, and the condition is on the other.
    let spec = ScanSpec { columns: Some([1].into()), ..by(index, vec![number(1, INTEGERS[0], 3)]) };
    let mut scan = s.store().scan(s, &rel, spec).unwrap();
    for query in [3, 20, 90] {
        scan.rescan(s, Some(vec![number(1, INTEGERS[0], query)])).unwrap();
        let mut found = Vec::new();
        while let Some(row) = scan.next(s, Default::default()).unwrap() {
            assert_eq!(row.row.0[1], None);
            found.push(row.row.need(1).unwrap().as_i32().unwrap());
        }
        let met = values.iter().filter(|(_, v)| v.is_some_and(|v| v < query));
        assert_eq!(sorted(found), met.map(|(id, _)| *id).collect::<Vec<i32>>());
    }
    assert!(scan.next(s, teseladb_rel_core::services::Direction::Backward).is_err());
}

#[test]
fn two_columns_are_looked_at_together() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let columns = [("id", INT4OID), ("a", INT4OID), ("b", INT8OID)];
    let table = db.table(&columns, &["id"]);
    let rows = (0..640).map(|i: i32| {
        vec![Some(i.into()), Some((i / 8).into()), Some(i64::from(i % 128 / 2).into())]
    });
    db.rows(table, rows.collect());
    let classes: Classes<'_> = &[(MINMAX, &[]), ("int8_minmax_multi_ops", &["values_per_range=8"])];
    let index = brin(&mut db, table, &[2, 3], classes).unwrap();
    let a = number(1, INTEGERS[0], 40);
    // The other side of the second one is an `integer`.
    let b = ScanKey { function: f::F_INT84LT, ..number(2, INTEGERS[0], 3) };
    assert_eq!(runs(&mut db, (table, index), std::slice::from_ref(&a)), (5, 10));
    assert_eq!(runs(&mut db, (table, index), std::slice::from_ref(&b)), (5, 10));
    let both = vec![a, b];
    assert_eq!(runs(&mut db, (table, index), &both), (3, 10));
    let met: Vec<i32> = (0..320).filter(|i| i % 128 / 2 < 3).collect();
    assert_eq!(sorted(db.firsts(table, by(index, both))), met);
}

#[test]
fn every_operator_of_boxes_finds_its_rows() {
    let mut random = Random(23);
    let mut db = Db::with(&MemoryKv::new(), functions());
    let table = db.table(&[("id", INT4OID), ("b", BOXOID)], &["id"]);
    let mut all: Vec<(i32, Rect)> = (0..700).map(|i| (i, random.rect())).collect();
    all.sort_by(|a, b| a.1.low.at[0].total_cmp(&b.1.low.at[0]));
    all.iter_mut().enumerate().for_each(|(i, (id, _))| *id = i as i32);
    let rows = all.iter().map(|(id, b)| vec![Some((*id).into()), Some(b.datum())]);
    let mut rows: Vec<_> = rows.collect();
    let last = rows.split_off(600);
    db.rows(table, rows);
    let index = brin(&mut db, table, &[2], &[("box_inclusion_ops", &[])]).unwrap();
    db.rows(table, last);
    for round in 0..2 {
        for (i, (name, function, test)) in OPERATORS.iter().enumerate() {
            // The class has every strategy of the R-tree but that it is the same, which is another number there.
            for _ in 0..5 {
                let query = random.rect();
                let query = if i == 5 { all[random.below(700) as usize].1 } else { query };
                let argument = Some(query.datum());
                let key = condition(1, i as u16 + 1, BOXOID, argument);
                let key = ScanKey { function: *function, ..key };
                let found = sorted(db.firsts(table, by(index, vec![key])));
                let met = all.iter().filter(|(_, b)| test(b, &query)).map(|(id, _)| *id);
                assert_eq!(found, met.collect::<Vec<i32>>(), "{name}");
            }
        }
        assert_eq!(merged(&mut db, (table, index), 1).loose, if round == 0 { 100 } else { 0 });
    }
}

#[test]
fn an_index_of_some_rows_has_those() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    // The tests have no expressions: the condition is the column itself.
    db.kit.session.slot::<teseladb_rel_nodes::pipeline::Pipeline>().evaluate =
        |_, _, row| Ok(row.get(3).cloned());
    let columns = [("id", INT4OID), ("n", INT4OID), ("live", pg_type::BOOLOID)];
    let table = db.table(&columns, &["id"]);
    let row = |id: i32, live: bool| vec![Some(id.into()), Some(id.into()), Some(live.into())];
    db.rows(table, (0..500).map(|id| row(id, id % 3 == 0)).collect());
    let node = teseladb_rel_nodes::to_text(&teseladb_rel_nodes::Node::List(vec![
        teseladb_rel_nodes::Node::Var(Box::default()),
    ]));
    let predicate = [(pg_index::INDPRED, Datum::text(node))];
    let index = brin_where(&mut db, table, &[2], &[(MINMAX, &[])], &predicate).unwrap();
    assert_eq!(count(&mut db, table, index, RUN), 3);
    let live = |db: &mut Db| sorted(db.firsts(table, by(index, vec![number(1, INTEGERS[0], 30)])));
    assert_eq!(live(&mut db), [0, 3, 6, 9, 12, 15, 18, 21, 24, 27]);
    let of = db.all(table);
    db.begin();
    db.update(table, &of[0].id, row(0, false));
    db.update(table, &of[1].id, row(1, true));
    db.commit();
    assert_eq!(count(&mut db, table, index, LOOSE), 1);
    for _ in 0..2 {
        assert_eq!(live(&mut db), [1, 3, 6, 9, 12, 15, 18, 21, 24, 27]);
        merged(&mut db, (table, index), 1);
    }
}

/// The texts of the summary of some rows as if they were a run, one by column.
fn summary(db: &mut Db, (table, index): (Oid, Oid), rows: &[Vec<Option<Datum>>]) -> Vec<String> {
    let index = reader(db, table, index).1;
    let s = &mut db.kit.session;
    let shape = Shape::new(s, &index).unwrap();
    let mut summary = shape.nothing();
    for row in rows {
        shape.add(s, &mut summary, row).unwrap();
    }
    shape.finish(s, &mut summary).unwrap();
    let outputs = [
        f::F_BRIN_MINMAX_MULTI_SUMMARY_OUT,
        f::F_BRIN_MINMAX_MULTI_SUMMARY_OUT,
        f::F_BRIN_BLOOM_SUMMARY_OUT,
        f::F_BRIN_BLOOM_SUMMARY_OUT,
    ];
    let texts = summary.into_iter().zip(outputs).map(|(column, output)| {
        let text = s.call(output, Oid::INVALID, &column.column.values).unwrap().unwrap();
        text.as_str().unwrap().to_owned()
    });
    texts.collect()
}

#[test]
fn the_summaries_are_those_of_the_reference() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let columns = [("a", INT4OID), ("f", FLOAT8OID), ("b", INT4OID), ("i", INT8OID)];
    let table = db.table(&columns, &[]);
    let classes: Classes<'_> = &[
        ("int4_minmax_multi_ops", &["values_per_range=8"]),
        ("float8_minmax_multi_ops", &["values_per_range=16"]),
        ("int4_bloom_ops", &[]),
        ("int8_bloom_ops", &["n_distinct_per_range=50", "false_positive_rate=0.05"]),
    ];
    let index = brin(&mut db, table, &[1, 2, 3, 4], classes).unwrap();
    let rows: Vec<Vec<Option<Datum>>> = (1..=100)
        .map(|x: i32| {
            let a = Some(Datum::from(x * x % 1000));
            let i = Some(Datum::from(i64::from(x) * 3));
            vec![a.clone(), Some((f64::from(x) / 7.0).into()), a, i]
        })
        .collect();
    let found = summary(&mut db, (table, index), &rows);
    // Taken from the reference with `brin_page_items`.
    let ranges = "{nranges: 4  nvalues: 0  maxvalues: 8 ranges: \
                  {\"0 ... 409\",\"441 ... 529\",\"561 ... 849\",\"889 ... 969\"}}";
    assert_eq!(found[0], ranges);
    assert!(found[1].starts_with("{nranges: 8  nvalues: 0  maxvalues: 16 ranges: {\"0.142857"));
    assert_eq!(found[2], "{mode: hashed  nhashes: 7  nbits: 280  nbits_set: 252}");
    assert_eq!(found[3], "{mode: hashed  nhashes: 4  nbits: 312  nbits_set: 234}");
}

fn call(db: &mut Db, function: Oid, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let args: Vec<_> = args.iter().cloned().map(Some).collect();
    db.begin();
    let result = db.kit.session.call(function, Oid::INVALID, &args);
    db.commit();
    result
}

#[test]
fn a_run_is_summarized_and_forgotten_by_hand() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let (table, mut values) = numbers(&mut db, 200);
    let index = brin(&mut db, table, &[2], &[(MINMAX, &[])]).unwrap();
    let all = [Datum::from(index)];
    let some = |block: i64| [Datum::from(index), Datum::from(block)];
    let summarize = |db: &mut Db, args: &[Datum]| {
        let function = if args.len() == 1 {
            f::F_BRIN_SUMMARIZE_NEW_VALUES
        } else {
            f::F_BRIN_SUMMARIZE_RANGE
        };
        call(db, function, args).unwrap().unwrap().as_i32().unwrap()
    };
    assert_eq!(summarize(&mut db, &all), 0);
    db.rows(table, (200..400).map(|i| row(i, Some(i))).collect());
    values.extend((200..400).map(|i| (i, Some(i))));
    assert_eq!(summarize(&mut db, &some(0)), 0);
    assert_eq!(count(&mut db, table, index, LOOSE), 200);
    assert_eq!(summarize(&mut db, &all), 3);
    assert_eq!(count(&mut db, table, index, LOOSE), 0);
    let before = count(&mut db, table, index, RUN);
    call(&mut db, f::F_BRIN_DESUMMARIZE_RANGE, &some(1)).unwrap();
    assert_eq!(count(&mut db, table, index, RUN), before - 1);
    assert_eq!(count(&mut db, table, index, LOOSE), 64);
    check(&mut db, (table, index), &values, None);
    assert_eq!(summarize(&mut db, &some(100)), 1);
    assert_eq!(count(&mut db, table, index, LOOSE), 0);
    check(&mut db, (table, index), &values, None);
    // There is nothing at that block.
    call(&mut db, f::F_BRIN_DESUMMARIZE_RANGE, &some(100)).unwrap();
}

#[test]
fn the_functions_say_what_is_wrong() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let (table, _) = numbers(&mut db, 10);
    let index = brin(&mut db, table, &[2], &[(MINMAX, &[])]).unwrap();
    let key = db.rel(table).indexes[0];
    let mut fails = |function: Oid, of: Oid, block: i64| -> SqlError {
        call(&mut db, function, &[of.into(), block.into()]).unwrap_err()
    };
    let (summarize, forget) = (f::F_BRIN_SUMMARIZE_RANGE, f::F_BRIN_DESUMMARIZE_RANGE);
    assert_eq!(fails(summarize, index, -1).message, "block number out of range: -1");
    let error = fails(forget, index, 4_294_967_295);
    assert_eq!(error.message, "block number out of range: 4294967295");
    assert_eq!(error.code, states::NUMERIC_VALUE_OUT_OF_RANGE);
    assert_eq!(fails(summarize, table, 0).message, "\"t\" is not an index");
    assert_eq!(fails(summarize, key, 0).message, "\"t_pkey\" is not a BRIN index");
    let missing = "could not open relation with OID 99999999";
    assert_eq!(fails(summarize, Oid(99_999_999), 0).message, missing);
}

#[test]
fn a_filter_that_does_not_fit_is_refused() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let (table, _) = numbers(&mut db, 10);
    let options = &["n_distinct_per_range=291000", "false_positive_rate=0.0001"][..];
    // Not more values are expected than the rows of a run.
    brin(&mut db, table, &[2], &[(BLOOM, options)]).unwrap();
    let wrong = &["n_distinct_per_range=-2"][..];
    let error = brin(&mut db, table, &[2], &[(BLOOM, wrong)]).unwrap_err();
    assert_eq!(error.message, "value -2 out of bounds for option \"n_distinct_per_range\"");
}

#[test]
fn the_distance_of_two_values_is_known() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    let interval = |time: i64, days: i32, months: i32| {
        let parts = [&time.to_le_bytes()[..], &days.to_le_bytes(), &months.to_le_bytes()];
        Datum::bytes(parts.concat())
    };
    let timetz = |time: i64, zone: i32| {
        Datum::bytes([&time.to_le_bytes()[..], &zone.to_le_bytes()].concat())
    };
    let (day, bytes) = (86_400_000_000, |bytes: &[u8]| Datum::bytes(bytes));
    let (nan, infinity) = (f64::NAN, f64::INFINITY);
    let cases: Vec<(Oid, Datum, Datum, f64)> = vec![
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_INT2, (-3_i16).into(), 4_i16.into(), 7.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_INT4, i32::MIN.into(), 0.into(), 2_147_483_648.0),
        // `oid` has the same function.
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_INT4, Oid(2).into(), Oid(9).into(), 7.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_INT8, 1_i64.into(), 9_i64.into(), 8.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_DATE, 1.into(), 9.into(), 8.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_TIME, 1_i64.into(), 9_i64.into(), 8.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_TIMESTAMP, 1_i64.into(), 9_i64.into(), 8.0),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_PG_LSN, 1_i64.into(), (-1_i64).into(), 2_f64.powi(64)),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_FLOAT4, 1.5_f32.into(), 2_f32.into(), 0.5),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_FLOAT8, 1.5.into(), nan.into(), infinity),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_FLOAT8, nan.into(), nan.into(), 0.0),
        // Blocks have room for 291 rows.
        (
            f::F_BRIN_MINMAX_MULTI_DISTANCE_TID,
            bytes(&[0, 0, 1, 0, 2, 0]),
            bytes(&[0, 0, 3, 0, 5, 0]),
            585.0,
        ),
        (
            f::F_BRIN_MINMAX_MULTI_DISTANCE_MACADDR,
            bytes(&[0; 6]),
            bytes(&[128, 0, 0, 0, 0, 0]),
            0.5,
        ),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_UUID, bytes(&[1; 16]), bytes(&[1; 16]), 0.0),
        // A month has 30 days.
        (
            f::F_BRIN_MINMAX_MULTI_DISTANCE_INTERVAL,
            interval(day / 2, 1, 0),
            interval(2 * day, 0, 1),
            30.5,
        ),
        (f::F_BRIN_MINMAX_MULTI_DISTANCE_TIMETZ, timetz(5, 0), timetz(1, 2), 1_999_996.0),
        (
            f::F_BRIN_MINMAX_MULTI_DISTANCE_INET,
            bytes(&[2, 8, 10, 9, 9, 9]),
            bytes(&[2, 32, 11, 0, 0, 0]),
            1.0 / 256.0,
        ),
        (
            f::F_BRIN_MINMAX_MULTI_DISTANCE_INET,
            bytes(&[2, 8, 10, 0, 0, 0]),
            bytes(&[[3, 8].as_slice(), &[0; 16]].concat()),
            1.0,
        ),
    ];
    for (function, a, b, far) in cases {
        let found = call(&mut db, function, &[a, b]).unwrap().unwrap().as_f64().unwrap();
        assert_eq!(found, far, "{function}");
    }
    let mut numeric = |text: &str| {
        let args = [Datum::text(text), Oid::INVALID.into(), (-1).into()];
        call(&mut db, f::F_NUMERIC_IN, &args).unwrap().unwrap()
    };
    let huge = format!("1{}", "0".repeat(400));
    let [one, many, huge, none] = ["1", "1000000.5", &huge, "NaN"].map(&mut numeric);
    for (a, b, far) in [
        (&one, &many, 999_999.5),
        (&one, &huge, infinity),
        (&one, &none, infinity),
        (&none, &none, 0.0),
    ] {
        let args = [a.clone(), b.clone()];
        let found = call(&mut db, f::F_BRIN_MINMAX_MULTI_DISTANCE_NUMERIC, &args);
        assert_eq!(found.unwrap().unwrap().as_f64().unwrap(), far);
    }
}
