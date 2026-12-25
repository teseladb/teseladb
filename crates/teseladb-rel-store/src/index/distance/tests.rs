use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_am, pg_amproc, pg_attribute, pg_opclass, pg_type::POINTOID};
use teseladb_rel_core::index_method::{
    DistanceMethod, DistanceType, ExtensionMethod, IntOption, Links, Match, MethodAnswer,
    SearchRows,
};
use teseladb_rel_core::index_support::{PLACEHOLDER, context};
use teseladb_rel_core::services::{ScanKey, ScanSpec};
use teseladb_rel_core::{Datum, FnTable, Oid, Row, SqlError, SqlResult, functions as f, states};

use crate::index::geometry::Point;
use crate::kv::memory::MemoryKv;
use crate::testing::{Db, by, condition};

const METHOD: Oid = Oid(50_001);
const FAMILY: Oid = Oid(50_002);
const CLASS: Oid = Oid(50_003);

/// The points of the tests: two dimensions, and only those in this square.
const KIND: DistanceType = DistanceType {
    name: "point",
    most: 2,
    dimensions: |v| Ok(if Point::read(v)?.at[1].is_nan() { 1 } else { 2 }),
    normalized: Some(|v| {
        let [x, y] = Point::read(v)?.at;
        Ok(Point { at: [x / x.hypot(y), y / x.hypot(y)] }.datum())
    }),
    check: Some(|v| {
        if Point::read(v)?.at[0] < 1000.0 {
            return Ok(());
        }
        Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too far"))
    }),
    rows: |function, links| {
        assert_eq!(links, LINKS);
        (function == "point_distance" && !CALLED.get()).then(|| Box::new(Points::default()) as _)
    },
};

const LINKS: Links = Links { most: 3, candidates: 7 };

thread_local! {
    /// Whether the type does not know the distance, and the function is called.
    static CALLED: Cell<bool> = const { Cell::new(false) };
    /// Whether the rows in memory miss the nearest when not all of them are asked for.
    static MISSES: Cell<bool> = const { Cell::new(false) };
}

/// The points in memory.
#[derive(Debug, Default)]
struct Points(BTreeMap<Vec<u8>, Vec<u8>>);

impl SearchRows for Points {
    fn put(&mut self, key: &[u8], entry: Option<&[u8]>) -> SqlResult<()> {
        match entry {
            Some(entry) => self.0.insert(key.to_vec(), entry.to_vec()),
            None => self.0.remove(key),
        };
        Ok(())
    }

    fn entry(&self, key: &[u8]) -> SqlResult<Option<Vec<u8>>> {
        Ok(self.0.get(key).cloned())
    }

    fn find(&self, keys: &[ScanKey], most: Option<usize>) -> SqlResult<Vec<Match>> {
        let to = keys[0].argument.as_ref().map(Point::read).transpose()?;
        let mut found = Vec::new();
        for (key, entry) in &self.0 {
            let [x, y] = Point::read(&Datum::bytes(entry))?.at;
            let far = to.as_ref().map_or(0.0, |to| (x - to.at[0]).hypot(y - to.at[1]));
            found.push(Match { key: key.clone(), entry: Rc::default(), score: -far as f32 });
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        if let Some(most) = most.filter(|most| *most < found.len()) {
            if MISSES.get() {
                found.remove(0);
            }
            found.truncate(most);
        }
        Ok(found)
    }

    fn bytes(&self) -> u64 {
        1
    }
}

const NEAR: DistanceMethod = DistanceMethod {
    name: "near",
    options: &[IntOption { name: "lists", default: 3, range: (1, 100) }],
    check: |options| match options {
        [13] => Err(SqlError::new(states::INVALID_PARAMETER_VALUE, "not that many")),
        _ => Ok(()),
    },
    type_function: 3,
    default_type: KIND,
    turning_function: Some(4),
    groups: Some("lists"),
    first: |_, options, rows| rows / f64::from(options[0]),
    in_order: 1.0,
    candidates: |s| s.guc.int("near.first", 1_000) as usize,
    is_strict: |s| s.guc.get("near.strict").is_some(),
    links: |_| LINKS,
    limit: |s| s.guc.get("near.most").and_then(|v| v.parse().ok()),
};

/// The functions of the method take the places of others of the catalogs that these tests do not use.
fn functions() -> FnTable {
    let mut table = FnTable::default();
    crate::register(&mut table);
    table.add(&[
        ("point_above", |_, c| {
            context::<MethodAnswer>(c)?.set().0 = Some(ExtensionMethod::Distance(NEAR));
            Ok(Some(PLACEHOLDER))
        }),
        ("point_vert", |_, c| {
            let [x, y] = Point::read(c.arg(0)?)?.at;
            Ok(Some(x.hypot(y).into()))
        }),
        ("point_distance", |_, c| {
            let (a, b) = (Point::read(c.arg(0)?)?, Point::read(c.arg(1)?)?);
            Ok(Some((a.at[0] - b.at[0]).hypot(a.at[1] - b.at[1]).into()))
        }),
    ]);
    table
}

fn point(x: f64, y: f64) -> Datum {
    Point { at: [x, y] }.datum()
}

/// A table with these points, numbered from 0, and the method with a class that has these functions.
fn points(points: &[Option<Datum>], support: &[(i16, Oid)]) -> (Db, Oid) {
    let mut db = Db::with(&MemoryKv::default(), functions());
    let table =
        db.table(&[("id", teseladb_rel_core::ids::pg_type::INT4OID), ("p", POINTOID)], &["id"]);
    let s = &mut db.kit.session;
    let mut add = |catalog, columns: i32, values: &[(i16, Datum)]| {
        let row = Row(vec![None; columns as usize]);
        let row = values.iter().fold(row, |row, (at, v)| row.with(*at, Some(v.clone())));
        s.catalog().insert(s, catalog, row).unwrap();
    };
    add(
        pg_am::ACCESS_METHOD_RELATION_ID,
        pg_am::NATTS_PG_AM,
        &[
            (pg_am::OID, METHOD.into()),
            (pg_am::AMNAME, "near".into()),
            (pg_am::AMHANDLER, f::F_POINT_ABOVE.into()),
            (pg_am::AMTYPE, pg_am::AMTYPE_INDEX.into()),
        ],
    );
    add(
        pg_opclass::OPERATOR_CLASS_RELATION_ID,
        pg_opclass::NATTS_PG_OPCLASS,
        &[
            (pg_opclass::OID, CLASS.into()),
            (pg_opclass::OPCMETHOD, METHOD.into()),
            (pg_opclass::OPCNAME, "near_ops".into()),
            (pg_opclass::OPCNAMESPACE, Oid(11).into()),
            (pg_opclass::OPCOWNER, Oid(10).into()),
            (pg_opclass::OPCFAMILY, FAMILY.into()),
            (pg_opclass::OPCINTYPE, POINTOID.into()),
            (pg_opclass::OPCDEFAULT, true.into()),
            (pg_opclass::OPCKEYTYPE, Oid::INVALID.into()),
        ],
    );
    for (number, function) in support {
        add(
            pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID,
            pg_amproc::NATTS_PG_AMPROC,
            &[
                (pg_amproc::OID, Oid(50_010 + *number as u32).into()),
                (pg_amproc::AMPROCFAMILY, FAMILY.into()),
                (pg_amproc::AMPROCLEFTTYPE, POINTOID.into()),
                (pg_amproc::AMPROCRIGHTTYPE, POINTOID.into()),
                (pg_amproc::AMPROCNUM, (*number).into()),
                (pg_amproc::AMPROC, (*function).into()),
            ],
        );
    }
    let row = |(i, p): (usize, &Option<Datum>)| vec![Some((i as i32).into()), p.clone()];
    db.rows(table, points.iter().enumerate().map(row).collect());
    (db, table)
}

const DISTANCE: (i16, Oid) = (1, f::F_POINT_DISTANCE);
const NORM: (i16, Oid) = (2, f::F_POINT_VERT);

/// Makes the index, with the dimensions of its column.
fn index(db: &mut Db, table: Oid, dimensions: i32) -> SqlResult<Oid> {
    let s = &mut db.kit.session;
    let key = [(pg_attribute::ATTRELID, table.into()), (pg_attribute::ATTNUM, 2i16.into())];
    let rows = s.catalog().scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &key)?;
    let row = rows[0].with(pg_attribute::ATTTYPMOD, Some(dimensions.into()));
    s.catalog().update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row)?;
    db.index_of((table, METHOD), &[2], &[POINTOID])
}

fn nearest(index: Oid, to: Option<Datum>) -> ScanSpec {
    let order_by = vec![ScanKey { function: f::F_POINT_DISTANCE, ..condition(1, 1, POINTOID, to) }];
    ScanSpec { order_by, ..by(index, Vec::new()) }
}

fn refused(result: SqlResult<Oid>) -> String {
    result.expect_err("it cannot be made").message.to_string()
}

#[test]
fn the_rows_come_from_the_nearest_and_follow_the_writes() {
    let line: Vec<_> = (0..40).map(|i| (i != 7).then(|| point(f64::from(i), 0.0))).collect();
    let (mut db, table) = points(&line, &[DISTANCE]);
    let index = index(&mut db, table, 2).unwrap();
    db.begin();
    let near = nearest(index, Some(point(6.9, 0.0)));
    let ids = db.firsts(table, near.clone());
    // The one without a point is not in the index.
    assert_eq!((ids.len(), &ids[..5]), (39, &[6, 8, 5, 9, 4][..]));

    let rows = db.all(table);
    let id_of = |n: i32| rows.iter().find(|r| r.row.need(1).unwrap().as_i32() == Ok(n)).unwrap();
    db.delete(table, &id_of(6).id);
    db.update(table, &id_of(39).id, vec![Some(39.into()), Some(point(7.0, 0.0))]);
    db.insert(table, vec![Some(100.into()), Some(point(6.5, 0.0))]);
    db.next();
    assert_eq!(db.firsts(table, near.clone())[..4], [39, 100, 8, 5]);
    db.rollback();
    db.begin();
    assert_eq!(db.firsts(table, near)[..3], [6, 8, 5]);
    // Near nothing, all of them come.
    assert_eq!(db.firsts(table, nearest(index, None)).len(), 39);
}

#[test]
fn a_class_with_a_norm_looks_only_at_directions() {
    let given = [point(9.0, 0.1), point(0.0, 0.0), point(1.0, 1.0), point(0.0, 5.0)];
    let (mut db, table) = points(&given.map(Some), &[DISTANCE, NORM]);
    let index = index(&mut db, table, 2).unwrap();
    db.begin();
    // The one of length zero has no direction and is not in the index.
    assert_eq!(db.firsts(table, nearest(index, Some(point(0.1, 0.2)))), [2, 3, 0]);
}

#[test]
fn a_scan_gives_at_most_what_its_method_says() {
    let line: Vec<_> = (0..30).map(|i| Some(point(f64::from(i), 0.0))).collect();
    let (mut db, table) = points(&line, &[DISTANCE]);
    let index = index(&mut db, table, 2).unwrap();
    db.kit.session.guc.set("near.most", "12");
    db.begin();
    let ids = db.firsts(table, nearest(index, Some(point(-1.0, 0.0))));
    assert_eq!(ids, (0..12).collect::<Vec<_>>());
}

#[test]
fn an_index_that_cannot_be_is_refused() {
    let one = [Some(point(1.0, 1.0))];
    let try_with = |dimensions, support: &[(i16, Oid)]| {
        let (mut db, table) = points(&one, support);
        refused(index(&mut db, table, dimensions))
    };
    assert_eq!(try_with(-1, &[DISTANCE]), "column does not have dimensions");
    let text = "point column cannot have more than 2 dimensions for near index";
    assert_eq!(try_with(3, &[DISTANCE]), text);
    let turning = [DISTANCE, (4, f::F_POINT_VERT)];
    let text = "dimensions must be greater than one for this opclass";
    assert_eq!(try_with(1, &turning), text);
    assert_eq!(try_with(1, &[DISTANCE]), "expected 1 dimensions, not 2");

    let (mut db, table) = points(&[Some(point(5000.0, 1.0))], &[DISTANCE]);
    assert_eq!(refused(index(&mut db, table, 2)), "too far");
}

#[test]
fn a_scan_needs_one_order_and_a_value_of_its_dimensions() {
    let (mut db, table) = points(&[Some(point(1.0, 1.0))], &[DISTANCE]);
    let index = index(&mut db, table, 2).unwrap();
    db.begin();
    let error = db.try_scan(table, by(index, Vec::new())).unwrap_err();
    assert_eq!(error.message, "cannot scan near index without order");
    let error = db.try_scan(table, nearest(index, Some(point(1.0, f64::NAN)))).unwrap_err();
    assert_eq!(error.message, "expected 2 dimensions, not 1");
}

#[test]
fn few_rows_for_the_groups_are_told() {
    for (rows, told) in [(2, true), (3, false)] {
        let line: Vec<_> = (0..rows).map(|i| Some(point(f64::from(i), 1.0))).collect();
        let (mut db, table) = points(&line, &[DISTANCE]);
        db.kit.notices.borrow_mut().clear();
        index(&mut db, table, 2).unwrap();
        let notices = db.kit.notices.borrow();
        let texts: Vec<_> = notices.iter().map(|n| n.message.to_string()).collect();
        assert_eq!(texts == ["near index created with little data"], told, "{texts:?}");
        drop(notices);
        // It is made again when the table is emptied.
        db.begin();
        db.kit.notices.borrow_mut().clear();
        let rel = db.kit.session.relation(table).unwrap();
        db.kit.session.store().truncate(&mut db.kit.session, &rel).unwrap();
        let notices = db.kit.notices.borrow();
        let texts: Vec<_> = notices.iter().map(|n| n.message.to_string()).collect();
        assert_eq!(texts, ["near index created with little data"]);
    }
}

#[test]
fn a_distance_the_type_does_not_know_is_worked_out_by_its_function() {
    let line: Vec<_> = (0..30).map(|i| Some(point(f64::from(i), 0.0))).collect();
    let (mut db, table) = points(&line, &[DISTANCE]);
    let index = index(&mut db, table, 2).unwrap();
    CALLED.set(true);
    db.begin();
    let near = nearest(index, Some(point(9.9, 0.0)));
    let ids = db.firsts(table, near.clone());
    assert_eq!((ids.len(), &ids[..3]), (30, &[10, 9, 11][..]));
    db.kit.session.guc.set("near.most", "2");
    assert_eq!(db.firsts(table, near), [10, 9]);
    assert_eq!(db.firsts(table, nearest(index, None)).len(), 2);
}

#[test]
fn a_scan_that_goes_on_gives_each_row_once() {
    let line: Vec<_> = (0..10).map(|i| Some(point(f64::from(i), 0.0))).collect();
    let (mut db, table) = points(&line, &[DISTANCE]);
    let index = index(&mut db, table, 2).unwrap();
    db.kit.session.guc.set("near.first", "4");
    MISSES.set(true);
    db.begin();
    let near = nearest(index, Some(point(-1.0, 0.0)));
    // The first ones do not have the nearest, which comes when all of them are looked for.
    assert_eq!(db.firsts(table, near.clone()), [1, 2, 3, 4, 0, 5, 6, 7, 8, 9]);
    // Unless the order matters more.
    db.kit.session.guc.set("near.strict", "on");
    assert_eq!(db.firsts(table, near), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
}
