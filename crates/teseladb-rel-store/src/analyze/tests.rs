use teseladb_rel_core::fmgr::{FnCall, FnState};
use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, INT4ARRAYOID, INT4MULTIRANGEOID, INT4OID, INT4RANGEOID, POINTOID, TEXTOID,
    TSVECTOROID, XIDOID,
};
use teseladb_rel_core::ids::{pg_index, pg_inherits, pg_statistic as st, pg_type};
use teseladb_rel_core::{FnTable, functions as f};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Const, Node, to_text};

use super::*;
use crate::kv::memory::MemoryKv;
use crate::testing::{Db, vector};

pub(super) fn db() -> Db {
    let mut table = FnTable::default();
    crate::register(&mut table);
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    Db::with(&MemoryKv::new(), table)
}

/// A value from its text.
pub(super) fn value(db: &mut Db, type_oid: Oid, text: &str) -> Datum {
    let s = &mut db.kit.session;
    let info = s.type_info(type_oid).unwrap();
    let element = if info.element.is_valid() { info.element } else { type_oid };
    let args = [Some(text.into()), Some(element.into()), Some((-1).into())];
    s.call(info.io[0], Oid::INVALID, &args).unwrap().unwrap()
}

/// A document of some words, without their places.
fn document(mut words: Vec<String>) -> Datum {
    words.sort();
    words.dedup();
    let mut out = (words.len() as u32).to_le_bytes().to_vec();
    let mut start = 0;
    for word in &words {
        out.extend((start << 12 | (word.len() as u32) << 1).to_le_bytes());
        start += word.len() as u32;
    }
    out.extend(words.concat().into_bytes());
    out.into()
}

fn row(db: &mut Db, i: i32) -> Vec<Option<Datum>> {
    let b = match i {
        _ if i % 10 == 0 => None,
        _ if i % 3 == 0 => Some((i % 5).into()),
        _ => Some(i.into()),
    };
    let point = [f64::from(i), 0.0].map(f64::to_le_bytes).concat();
    let third = if i % 11 == 0 { "NULL".into() } else { (i % 30).to_string() };
    let array = format!("{{{0},{1},{third},{0}}}", i % 4, i % 7);
    let from = i % 60;
    let range = match i {
        _ if i % 9 == 0 => "empty".into(),
        _ if i % 50 == 1 => format!("(,{i})"),
        _ => format!("[{from},{})", from + 1 + i % 17),
    };
    let ranges = match i {
        _ if i % 9 == 0 => Some("{}".into()),
        _ if i % 8 == 0 => None,
        _ => Some(format!("{{[{from},{}),[{},{})}}", from + 2, from + 10, from + 11 + i % 5)),
    };
    let wide = if i % 50 == 0 { format!("{i:032}").repeat(2100) } else { format!("k{}", i % 9) };
    vec![
        Some(i.into()),
        Some((i * 7919 % 100).into()),
        b,
        Some(format!("v{}", i * i % 37).into()),
        Some(point.into()),
        Some(Oid((i * i % 13) as u32).into()),
        Some(value(db, INT4ARRAYOID, &array)),
        Some(value(db, INT4RANGEOID, &range)),
        ranges.map(|text: String| value(db, INT4MULTIRANGEOID, &text)),
        Some(document((1..=4).map(|k| format!("w{}", i * k % (k * 9))).collect())),
        Some(wide.into()),
    ]
}

pub(super) fn set_column(db: &mut Db, relation: Oid, number: i16, changes: &[(i16, Datum)]) {
    let s = &mut db.kit.session;
    let key = [(pg_attribute::ATTRELID, relation.into()), (pg_attribute::ATTNUM, number.into())];
    let catalog = s.catalog();
    let found = catalog.scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &key).unwrap();
    let row = changes.iter().fold((*found[0]).clone(), |r, (c, v)| r.with(*c, Some(v.clone())));
    catalog.update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row).unwrap();
}

/// A constant that stands for the expression of an index, as these tests evaluate it.
fn stand_in(type_oid: Oid) -> Node {
    Node::Const(Box::new(Const {
        consttype: type_oid,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen: 4,
        constbyval: true,
        constvalue: None,
        location: -1,
    }))
}

/// The columns of `pg_statistic` after the first, but `stainherit`, as the client of the reference writes them.
fn shown(db: &mut Db, relation: Oid) -> Vec<String> {
    let s = &mut db.kit.session;
    let key = [(st::STARELID, relation.into())];
    let catalog = s.catalog();
    let mut rows = catalog.scan(s, st::STATISTIC_RELATION_ID, &key).unwrap();
    rows.sort_by_key(|row| row.need(st::STAATTNUM).unwrap().as_i16().unwrap());
    rows.iter().map(|row| row_text(s, row)).collect()
}

/// A row of `pg_statistic`, as the client of the reference writes it.
pub(super) fn row_text(s: &mut Session, row: &Row) -> String {
    let mut cells = Vec::new();
    {
        for column in (st::STAATTNUM..=st::STAVALUES5).filter(|c| *c != st::STAINHERIT) {
            cells.push(match row.get(column) {
                None => "-".into(),
                Some(Datum::Float4(n)) => {
                    let text = s.call(f::F_FLOAT4OUT, Oid::INVALID, &[Some((*n).into())]);
                    text.unwrap().unwrap().as_str().unwrap().to_owned()
                }
                Some(Datum::Int2(n)) => n.to_string(),
                Some(Datum::Int4(n)) => n.to_string(),
                Some(Datum::Oid(n)) => n.to_string(),
                Some(array) => {
                    let text = s.call(f::F_ARRAY_OUT, Oid::INVALID, &[Some(array.clone())]);
                    text.unwrap().unwrap().as_str().unwrap().to_owned()
                }
            });
        }
    }
    cells.join("|")
}

/// The statistics of `reference.txt` are those of the reference for these same rows.
#[test]
fn the_statistics_of_each_type_are_those_of_the_reference() {
    let mut db = db();
    let types = [
        ("id", INT4OID),
        ("a", INT4OID),
        ("b", INT4OID),
        ("c", TEXTOID),
        ("d", POINTOID),
        ("e", XIDOID),
        ("f", INT4ARRAYOID),
        ("g", INT4RANGEOID),
        ("h", INT4MULTIRANGEOID),
        ("i", TSVECTOROID),
        ("j", TEXTOID),
    ];
    let t = db.table(&types, &["id"]);
    let targets = [(2, 10), (3, 10), (4, 5), (7, 3), (8, 6), (9, 6), (10, 3), (6, 4)];
    for (number, target) in targets {
        set_column(&mut db, t, number, &[(pg_attribute::ATTSTATTARGET, (target as i16).into())]);
    }
    for number in [4, 11] {
        let collation = [(pg_attribute::ATTCOLLATION, C_COLLATION_OID.into())];
        set_column(&mut db, t, number, &collation);
    }
    set_column(&mut db, t, 11, &[(pg_attribute::ATTSTORAGE, pg_type::TYPSTORAGE_EXTERNAL.into())]);
    db.kit.session.slot::<Pipeline>().evaluate = |_, node, row| {
        if matches!(node, Node::Const(c) if c.consttype == BOOLOID) {
            return Ok(Some((row.need(2)?.as_i32()? < 50).into()));
        }
        Ok(match row.get(3) {
            Some(b) => Some((b.as_i32()? + 1).into()),
            None => None,
        })
    };
    let expressions = Node::List(vec![stand_in(INT4OID)]);
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(
        teseladb_rel_core::ids::pg_type::INT2OID,
    );
    let columns = teseladb_rel_core::array::Array::vector(
        teseladb_rel_core::ids::pg_type::INT2OID,
        vec![Some(0i16.into())],
    );
    let changes = [
        (pg_index::INDKEY, columns.to_datum(layout.unwrap()).unwrap()),
        (pg_index::INDEXPRS, Datum::text(to_text(&expressions))),
        (pg_index::INDPRED, Datum::text(to_text(&stand_in(BOOLOID)))),
        (pg_index::INDCOLLATION, vector(Oid::INVALID)),
    ];
    let index = db.index_with(t, &[2], false, &changes).unwrap();
    let rows = (0..1000).map(|i| row(&mut db, i)).collect();
    db.rows(t, rows);
    db.begin();
    relation(&mut db.kit.session, t, &Options::default()).unwrap();
    db.commit();
    let found = [shown(&mut db, t), shown(&mut db, index)].concat();
    let expected: Vec<_> = include_str!("reference.txt").lines().collect();
    assert_eq!(found.len(), expected.len());
    for (found, expected) in found.iter().zip(expected) {
        assert_eq!(found, expected);
    }
    let rows_of = |db: &mut Db, oid| db.rel(oid).row.need(pg_class::RELTUPLES).unwrap().clone();
    assert_eq!(rows_of(&mut db, t), Datum::Float4(1000.0));
    assert_eq!(rows_of(&mut db, index), Datum::Float4(500.0));
    // Once more, over the ones there are.
    db.begin();
    relation(&mut db.kit.session, t, &Options::default()).unwrap();
    db.commit();
    assert_eq!(shown(&mut db, t).len(), 11);
}

#[test]
fn the_columns_asked_for_are_checked() {
    let mut db = db();
    let t = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    db.rows(t, vec![vec![Some(1.into()), None]]);
    let mut ask = |names: &[&str]| {
        let columns = Some(names.iter().map(|n| (*n).to_owned()).collect());
        db.begin();
        let done = relation(&mut db.kit.session, t, &Options { columns, ..Options::default() });
        db.commit();
        done
    };
    let error = ask(&["x"]).unwrap_err();
    assert_eq!(error.message, "column \"x\" of relation \"t\" does not exist");
    let error = ask(&["n", "n"]).unwrap_err();
    assert_eq!(error.message, "column \"n\" of relation \"t\" appears more than once");
    ask(&["n"]).unwrap();
    assert_eq!(shown(&mut db, t), ["2|1|4|0".to_owned() + &"|0".repeat(15) + &"|-".repeat(10)]);
    let given = teseladb_rel_core::ids::pg_type::TEXTOID;
    let options = teseladb_rel_testkit::vector(given, &["n_distinct=-0.25"]);
    set_column(&mut db, t, 2, &[(pg_attribute::ATTOPTIONS, options)]);
    db.rows(t, vec![vec![Some(2.into()), Some(3.into())]]);
    db.begin();
    relation(&mut db.kit.session, t, &Options::default()).unwrap();
    db.commit();
    let found = &shown(&mut db, t)[1];
    assert!(found.starts_with("2|0.5|4|-0.25|"), "{found}");
}

#[test]
fn a_sample_of_a_large_table_says_how_many_rows_it_has() {
    let mut db = db();
    let t = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    for number in [1, 2] {
        set_column(&mut db, t, number, &[(pg_attribute::ATTSTATTARGET, 1i16.into())]);
    }
    db.rows(t, (0..5000).map(|i| vec![Some(i.into()), Some((i % 2).into())]).collect());
    // Rows that go to another key do not count twice.
    let moved: Vec<_> = db.all(t).into_iter().take(1000).collect();
    db.begin();
    for (i, row) in moved.iter().enumerate() {
        db.update(t, &row.id, vec![Some((10_000 + i as i32).into()), Some(1.into())]);
    }
    db.commit();
    db.begin();
    relation(&mut db.kit.session, t, &Options::default()).unwrap();
    db.commit();
    let rows = db.rel(t).row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap();
    assert!((4400.0..5600.0).contains(&rows), "{rows}");
    let key = [t.into(), 2i16.into(), false.into()];
    let stats = db.kit.session.need(CacheId::Statrelattinh, &key).unwrap();
    assert_eq!(stats.need(st::STADISTINCT).unwrap(), &Datum::Float4(2.0));
}

#[test]
fn only_what_is_more_common_than_the_rest_is_kept() {
    // Three hundred rows of a million, with a thousand different values: twenty of one are many, and two are chance.
    assert_eq!(standard::worth_keeping(&[20, 2, 2], 1000.0, 0.0, (300.0, 1e6)), 1);
    assert_eq!(standard::worth_keeping(&[2, 2], 1000.0, 0.0, (300.0, 1e6)), 0);
    // With all the rows at hand, all of them.
    assert_eq!(standard::worth_keeping(&[2, 2], 1000.0, 0.0, (300.0, 300.0)), 2);
}

#[test]
fn a_table_that_has_changed_enough_is_analyzed_by_itself() {
    let mut db = db();
    let t = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    let row = |i: i32| vec![Some(i.into()), Some((i % 5).into())];
    let run = |db: &mut Db| {
        assert!(auto::run(&mut db.kit.session).unwrap().is_empty());
        db.rel(t).row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap()
    };
    db.rows(t, (0..20).map(row).collect());
    assert!(run(&mut db) <= 0.0);
    db.rows(t, (20..500).map(row).collect());
    assert_eq!(run(&mut db), 500.0);
    assert_eq!(shown(&mut db, t).len(), 2);
    let score = |db: &mut Db| {
        db.begin();
        let s = &mut db.kit.session;
        let info =
            s.function(teseladb_rel_core::functions::F_PG_STAT_GET_AUTOVACUUM_SCORES).unwrap();
        let mut state = FnState::default();
        let mut call =
            FnCall { args: &[], collation: Oid::INVALID, info: &info, state: &mut state };
        auto::scores(s, &mut call).unwrap();
        db.commit();
        let row = state.set.rows.unwrap().into_iter().find(|r| r.oid(1) == Ok(t)).unwrap();
        let number = |at: i16| row.need(at).unwrap().as_f64().unwrap();
        assert_eq!((number(2), number(3), number(5)), (number(7), 0.0, 0.0));
        (number(7), row.bool(9).unwrap())
    };
    assert_eq!(score(&mut db), (0.0, false));
    // Again only after the changes of a tenth of it and fifty more.
    db.begin();
    assert!(auto::due(&mut db.kit.session).unwrap().is_empty());
    for row in db.all(t).into_iter().take(200) {
        db.delete(t, &row.id);
    }
    db.commit();
    // Two hundred of the hundred that can, but for those that wait to be told: one in sixteen of the five hundred before.
    let (scored, due) = score(&mut db);
    assert!((1.68..=2.0).contains(&scored) && due, "{scored}");
    assert_eq!(run(&mut db), 300.0);
    db.rows(t, (1000..1400).map(row).collect());
    db.kit.session.guc.set("autovacuum", "off");
    assert_eq!(run(&mut db), 300.0);
    db.kit.session.guc.set("autovacuum", "on");
    let given = teseladb_rel_core::ids::pg_type::TEXTOID;
    let options = teseladb_rel_testkit::vector(given, &["autovacuum_enabled=false"]);
    db.change(pg_class::RELATION_RELATION_ID, t, &[(pg_class::RELOPTIONS, options)]);
    assert_eq!(run(&mut db), 300.0);
    let options = teseladb_rel_testkit::vector(given, &["autovacuum_analyze_threshold=10"]);
    db.change(pg_class::RELATION_RELATION_ID, t, &[(pg_class::RELOPTIONS, options)]);
    assert_eq!(run(&mut db), 700.0);
}

#[test]
fn a_table_has_statistics_of_those_that_inherit_from_it() {
    let mut db = db();
    let parent = db.table(&[("id", INT4OID), ("n", INT4OID)], &["id"]);
    let child = db.kit.table("child", &[("n", INT4OID), ("id", INT4OID)], &["id"]);
    db.rows(parent, (0..100).map(|i| vec![Some(i.into()), Some(1.into())]).collect());
    db.rows(child, (0..300).map(|i| vec![Some(2.into()), Some(i.into())]).collect());
    db.begin();
    let s = &mut db.kit.session;
    let link =
        Row(vec![Some(child.into()), Some(parent.into()), Some(1.into()), Some(false.into())]);
    s.catalog().insert(s, pg_inherits::INHERITS_RELATION_ID, link).unwrap();
    db.commit();
    let subclass = [(pg_class::RELHASSUBCLASS, true.into())];
    db.change(pg_class::RELATION_RELATION_ID, parent, &subclass);
    let of = |db: &mut Db, inherited: bool| {
        let key = [parent.into(), 2i16.into(), inherited.into()];
        let row = db.kit.session.lookup(CacheId::Statrelattinh, &key).unwrap();
        row.map(|row| row.need(st::STADISTINCT).unwrap().as_f32().unwrap())
    };
    let analyze = |db: &mut Db| {
        db.begin();
        relation(&mut db.kit.session, parent, &Options::default()).unwrap();
        db.commit();
    };
    analyze(&mut db);
    assert_eq!((of(&mut db, false), of(&mut db, true)), (Some(1.0), Some(2.0)));
    // The rows of the table are only its own.
    assert_eq!(db.rel(parent).row.need(pg_class::RELTUPLES).unwrap(), &Datum::Float4(100.0));
    // Without it, the table no longer says that somebody inherits.
    db.begin();
    let s = &mut db.kit.session;
    let key = [(pg_inherits::INHPARENT, parent.into())];
    let catalog = s.catalog();
    for row in catalog.scan(s, pg_inherits::INHERITS_RELATION_ID, &key).unwrap() {
        catalog.delete(s, pg_inherits::INHERITS_RELATION_ID, &row).unwrap();
    }
    db.commit();
    analyze(&mut db);
    let has = db.rel(parent).row.need(pg_class::RELHASSUBCLASS).unwrap().clone();
    assert_eq!(has, Datum::Bool(false));
    // One with partitions that lost them all has no rows.
    let parted = (pg_class::RELKIND, Datum::Char(pg_class::RELKIND_PARTITIONED_TABLE));
    db.change(pg_class::RELATION_RELATION_ID, parent, &[parted, subclass[0].clone()]);
    analyze(&mut db);
    assert_eq!(db.rel(parent).row.need(pg_class::RELTUPLES).unwrap(), &Datum::Float4(0.0));
}

#[test]
fn the_planner_measures_a_table_without_its_indexes() {
    let mut db = db();
    let table = db.table(&[("a", INT4OID), ("b", INT4OID)], &[]);
    db.rows(table, (0..200).map(|i| vec![Some(i.into()), Some((i % 7).into())]).collect());
    let measured = |db: &mut Db, oid: Oid| {
        let rel = db.rel(oid);
        db.begin();
        let s = &mut db.kit.session;
        let place = s.store().placement(s, &rel).unwrap();
        db.commit();
        (place.rows, place.bytes)
    };
    let alone = measured(&mut db, table);
    assert_eq!(alone.0, 200.0);
    let index = db.index(table, "by_b", &[2], false);
    db.begin();
    db.build(table, index).unwrap();
    db.commit();
    assert_eq!(measured(&mut db, table), alone);
    let of_index = measured(&mut db, index);
    assert_eq!(of_index.0, 200.0);
    assert!(of_index.1 > 0);
}
