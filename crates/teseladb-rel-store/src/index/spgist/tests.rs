use teseladb_rel_core::ids::pg_am::{GIST_AM_OID, SPGIST_AM_OID};
use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::ids::pg_type::{
    BOXOID, INETOID, INT4OID, OIDOID, POINTOID, POLYGONOID, TEXTOID,
};
use teseladb_rel_core::services::{ScanKey, ScanSpec};
use teseladb_rel_core::{Datum, FnTable, Oid, functions as f};
use teseladb_rel_types::inet::Inet;

use crate::index::geometry::{Point, Rect, less, more, near};
use crate::index::gist::tests::{OPERATORS, Random, functions, key as box_key, sorted};
use crate::index::network::strategy as net;
use crate::key::default_class;
use crate::kv::memory::MemoryKv;
use crate::testing::{Db, by, condition, vector};

/// The operators of a class: the strategy, the function and the collation.
type Operator = (u16, Oid);

/// The rows of a table whose second column meets a condition, one by one.
fn one_by_one(db: &mut Db, table: Oid, key: &ScanKey) -> Vec<i32> {
    let mut out = Vec::new();
    for row in db.all(table) {
        let Some(value) = row.row.get(2) else { continue };
        let args = [Some(value.clone()), key.argument.clone()];
        let met = db.kit.session.call(key.function, key.collation, &args).unwrap();
        if met == Some(true.into()) {
            out.push(row.row.need(1).unwrap().as_i32().unwrap());
        }
    }
    out
}

/// Every operator finds what it finds one by one, and some of the queries find rows and leave others.
fn check(db: &mut Db, (table, index): (Oid, Oid), keys: &[ScanKey]) {
    let all = db.all(table).len();
    let mut useful = 0;
    for key in keys {
        let wanted = one_by_one(db, table, key);
        let found = db.firsts(table, by(index, vec![key.clone()]));
        assert_eq!(sorted(found), sorted(wanted.clone()), "{key:?}");
        useful += usize::from(!wanted.is_empty() && wanted.len() < all);
    }
    assert!(useful * 3 >= keys.len(), "{useful} of {}", keys.len());
    let nulls = db.all(table).iter().filter(|r| r.row.get(2).is_none()).count();
    for (strategy, count) in [(0, nulls), (1, all - nulls)] {
        let keys = vec![condition(1, strategy, OIDOID, None)];
        assert_eq!(db.firsts(table, by(index, keys)).len(), count);
    }
    let mut every = db.firsts(table, by(index, vec![]));
    assert_eq!(every.len(), all);
    every.sort_unstable();
    every.dedup();
    assert_eq!(every.len(), all);
}

/// Rows with a value each, the last of them added once the index is made.
fn table(db: &mut Db, type_oid: Oid, values: Vec<Option<Datum>>, stored: Oid) -> (Oid, Oid) {
    table_by(db, SPGIST_AM_OID, type_oid, values, stored)
}

fn table_by(
    db: &mut Db,
    method: Oid,
    type_oid: Oid,
    values: Vec<Option<Datum>>,
    stored: Oid,
) -> (Oid, Oid) {
    let table = db.table(&[("id", INT4OID), ("v", type_oid)], &["id"]);
    let row = |(i, v): (usize, Option<Datum>)| vec![Some((i as i32).into()), v];
    let mut rows: Vec<_> = values.into_iter().enumerate().map(row).collect();
    let last = rows.split_off(rows.len() - rows.len() / 10);
    db.rows(table, rows);
    let index = db.index_of((table, method), &[2], &[stored]).unwrap();
    db.rows(table, last);
    (table, index)
}

/// Fills an index again.
fn rebuild(db: &mut Db, (table, index): (Oid, Oid)) {
    db.begin();
    db.build(table, index).unwrap();
    db.commit();
}

fn text_functions() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    crate::register(&mut table);
    table
}

const TEXT: [Operator; 10] = [
    (1, f::F_TEXT_PATTERN_LT),
    (2, f::F_TEXT_PATTERN_LE),
    (3, f::F_TEXTEQ),
    (4, f::F_TEXT_PATTERN_GE),
    (5, f::F_TEXT_PATTERN_GT),
    (11, f::F_TEXT_LT),
    (12, f::F_TEXT_LE),
    (14, f::F_TEXT_GE),
    (15, f::F_TEXT_GT),
    (28, f::F_STARTS_WITH),
];

#[test]
fn every_operator_of_texts_finds_its_rows() {
    let mut random = Random(41);
    let mut db = Db::with(&MemoryKv::new(), text_functions());
    teseladb_rel_types::prepare(&mut db.kit.session);
    let long = "largo".repeat(1200);
    let mut values = Vec::new();
    for i in 0..3000 {
        let mut text = String::new();
        // Some start the same, some are the same, some are the start of others and some are longer than a node.
        text.push_str(
            ["", "comun/", "comun/otra/", "ñandú ", "Comun/", &long][i % 6 % (5 + i / 2990)],
        );
        for _ in 0..random.below(7) as usize {
            text.push(['a', 'b', 'é', 'Z', ' '][random.below(5) as usize]);
        }
        values.push((i % 97 != 0).then(|| Datum::text(text)));
    }
    values.extend((0..900).map(|_| Some(Datum::text("igual"))));
    let of = table(&mut db, TEXTOID, values, TEXTOID);
    let queries =
        ["", "comun/", "comun/a", "ñand", "igual", "comun/otra/ab", "Z", "zz", "aé", &long];
    for collation in [Oid(100), C_COLLATION_OID] {
        let changes = [(pg_index::INDCOLLATION, vector(collation))];
        db.change(pg_index::INDEX_RELATION_ID, of.1, &changes);
        rebuild(&mut db, of);
        let mut keys = Vec::new();
        for (strategy, function) in TEXT {
            for query in queries {
                let condition = condition(1, strategy, TEXTOID, Some(Datum::text(query)));
                keys.push(ScanKey { function, collation, ..condition });
            }
        }
        check(&mut db, of, &keys);
    }
    let two = [(4, f::F_TEXT_PATTERN_GE, "comun/b"), (1, f::F_TEXT_PATTERN_LT, "comun/z")];
    let keys: Vec<_> = two
        .into_iter()
        .map(|(strategy, function, text)| {
            let condition = condition(1, strategy, TEXTOID, Some(Datum::text(text)));
            ScanKey { function, collation: C_COLLATION_OID, ..condition }
        })
        .collect();
    let first = one_by_one(&mut db, of.0, &keys[0]);
    let second = one_by_one(&mut db, of.0, &keys[1]);
    let both: Vec<i32> = first.into_iter().filter(|i| second.contains(i)).collect();
    assert!(!both.is_empty());
    assert_eq!(sorted(db.firsts(of.0, by(of.1, keys))), sorted(both));
}

/// The operators of the points, which are of another crate.
fn point_functions() -> FnTable {
    fn two(c: &teseladb_rel_core::FnCall<'_>) -> teseladb_rel_core::SqlResult<(Point, Point)> {
        Ok((Point::read(c.arg(0)?)?, Point::read(c.arg(1)?)?))
    }
    let mut table = functions();
    table.add(&[
        ("point_left", |_, c| two(c).map(|(a, b)| Some(less(a.at[0], b.at[0]).into()))),
        ("point_right", |_, c| two(c).map(|(a, b)| Some(more(a.at[0], b.at[0]).into()))),
        ("point_below", |_, c| two(c).map(|(a, b)| Some(less(a.at[1], b.at[1]).into()))),
        ("point_above", |_, c| two(c).map(|(a, b)| Some(more(a.at[1], b.at[1]).into()))),
        ("point_eq", |_, c| {
            two(c).map(|(a, b)| Some((near(a.at[0], b.at[0]) && near(a.at[1], b.at[1])).into()))
        }),
        ("on_pb", |_, c| {
            let (point, area) = (Point::read(c.arg(0)?)?, Rect::read(c.arg(1)?)?);
            let within = |i: usize| (area.low.at[i]..=area.high.at[i]).contains(&point.at[i]);
            Ok(Some((within(0) && within(1)).into()))
        }),
    ]);
    table
}

/// The distances of the rows an index gives from the nearest are those of all of them in order.
fn check_nearest(db: &mut Db, (table, index): (Oid, Oid), function: Oid, from: Point) {
    let order = ScanKey { function, ..condition(1, 15, POINTOID, Some(from.datum())) };
    let spec = ScanSpec { order_by: vec![order], ..by(index, vec![]) };
    let (found, all) = (db.scan(table, spec), db.all(table));
    assert_eq!(found.len(), all.len());
    let s = &mut db.kit.session;
    let mut distances = |rows: &[teseladb_rel_core::services::StoredRow]| {
        let mut out = Vec::new();
        for row in rows {
            let Some(value) = row.row.get(2) else {
                out.push(f64::INFINITY);
                continue;
            };
            let args = [Some(value.clone()), Some(from.datum())];
            out.push(s.call(function, Oid::INVALID, &args).unwrap().unwrap().as_f64().unwrap());
        }
        out
    };
    let (found, mut wanted) = (distances(&found), distances(&all));
    wanted.sort_by(f64::total_cmp);
    assert_eq!(found, wanted);
}

#[test]
fn every_operator_of_points_finds_its_rows() {
    let mut random = Random(17);
    let mut db = Db::with(&MemoryKv::new(), point_functions());
    let mut values = Vec::new();
    for i in 0..2500 {
        // Many are the same, or on the same line.
        let point = match i % 5 {
            0 => Point { at: [500.0, 500.0] },
            1 => Point { at: [500.0, random.below(1000)] },
            _ => random.point(),
        };
        values.push((i % 83 != 0).then(|| point.datum()));
    }
    let of = table(&mut db, POINTOID, values, POINTOID);
    let mut keys = Vec::new();
    for (strategy, function) in [
        (1, f::F_POINT_LEFT),
        (5, f::F_POINT_RIGHT),
        (6, f::F_POINT_EQ),
        (10, f::F_POINT_BELOW),
        (11, f::F_POINT_ABOVE),
        (29, f::F_POINT_BELOW),
        (30, f::F_POINT_ABOVE),
    ] {
        for query in [Point { at: [500.0; 2] }, random.point(), random.point()] {
            let condition = condition(1, strategy, POINTOID, Some(query.datum()));
            keys.push(ScanKey { function, ..condition });
        }
    }
    for side in [0.0, 30.0, 200.0, 800.0] {
        let low = Point { at: [random.below(500), random.below(500)] };
        let query = Rect { high: Point { at: [low.at[0] + side, low.at[1] + side] }, low };
        let condition = condition(1, 8, BOXOID, Some(query.datum()));
        keys.push(ScanKey { function: f::F_ON_PB, ..condition });
    }
    check(&mut db, of, &keys);
    check_nearest(&mut db, of, f::F_POINT_DISTANCE, Point { at: [480.0, 610.0] });
    // The k-d tree.
    let quad = default_class(&mut db.kit.session, SPGIST_AM_OID, POINTOID).unwrap().unwrap();
    let kd = kd_class(&mut db);
    assert_ne!(quad, kd);
    db.change(pg_index::INDEX_RELATION_ID, of.1, &[(pg_index::INDCLASS, vector(kd))]);
    rebuild(&mut db, of);
    check(&mut db, of, &keys);
    check_nearest(&mut db, of, f::F_POINT_DISTANCE, Point { at: [480.0, 610.0] });
}

fn kd_class(db: &mut Db) -> Oid {
    use teseladb_rel_core::ids::pg_opclass;
    let s = &mut db.kit.session;
    let rows = s.catalog().scan(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &[]).unwrap();
    let named = |r: &teseladb_rel_core::Row| {
        let name = r.need(pg_opclass::OPCNAME).unwrap().as_bytes().unwrap();
        name.starts_with(b"kd_point_ops")
    };
    rows.iter().find(|r| named(r)).unwrap().oid(pg_opclass::OID).unwrap()
}

/// A polygon as it is kept, with only the box around it.
fn polygon(area: &Rect) -> Datum {
    let mut bytes = 0_i32.to_le_bytes().to_vec();
    bytes.extend_from_slice(area.datum().as_bytes().unwrap());
    bytes.into()
}

#[test]
fn every_operator_of_boxes_finds_its_rows() {
    let mut random = Random(29);
    let mut table_of = functions();
    table_of.add(&[
        ("poly_overlap", |_, c| {
            let (a, b) = (Rect::of_polygon(c.arg(0)?)?, Rect::of_polygon(c.arg(1)?)?);
            Ok(Some((OPERATORS[2].2)(&a, &b).into()))
        }),
        ("poly_left", |_, c| {
            let (a, b) = (Rect::of_polygon(c.arg(0)?)?, Rect::of_polygon(c.arg(1)?)?);
            Ok(Some((OPERATORS[0].2)(&a, &b).into()))
        }),
        ("dist_polyp", |_, c| {
            // Farther than the box, as that of what is inside it is.
            let (a, point) = (Rect::of_polygon(c.arg(0)?)?, Point::read(c.arg(1)?)?);
            let beside =
                |i: usize| (a.low.at[i] - point.at[i]).max(point.at[i] - a.high.at[i]).max(0.0);
            Ok(Some((beside(0).hypot(beside(1)) + a.high.at[0] - a.low.at[0]).into()))
        }),
    ]);
    let mut db = Db::with(&MemoryKv::new(), table_of);
    let boxes: Vec<Option<Rect>> =
        (0..2000).map(|i| (i % 71 != 0).then(|| random.rect())).collect();
    let of = table(&mut db, BOXOID, boxes.iter().map(|b| b.map(|b| b.datum())).collect(), BOXOID);
    let mut keys = Vec::new();
    for strategy in 1..=12 {
        for wide in [0.0, 300.0] {
            let mut query = random.rect();
            if strategy == 6 || strategy == 7 {
                query = boxes[1500 + wide as usize].unwrap();
            }
            if strategy != 6 && strategy != 7 {
                query.high.at.iter_mut().for_each(|n| *n += wide);
            }
            keys.push(box_key(1, strategy, &query));
        }
    }
    check(&mut db, of, &keys);
    let polygons = boxes.iter().map(|b| b.as_ref().map(polygon)).collect();
    let of = table(&mut db, POLYGONOID, polygons, BOXOID);
    let query = Rect { high: Point { at: [700.0; 2] }, low: Point { at: [450.0; 2] } };
    let mut keys = Vec::new();
    for (strategy, function) in [(1, f::F_POLY_LEFT), (3, f::F_POLY_OVERLAP)] {
        let condition = condition(1, strategy, POLYGONOID, Some(polygon(&query)));
        keys.push(ScanKey { function, ..condition });
    }
    check(&mut db, of, &keys);
    check_nearest(&mut db, of, f::F_DIST_POLYP, Point { at: [310.0, 320.0] });
}

const NETWORKS: [Operator; 11] = [
    (net::OVERLAP, f::F_NETWORK_OVERLAP),
    (net::EQUAL, f::F_NETWORK_EQ),
    (net::NOT_EQUAL, f::F_NETWORK_NE),
    (net::LESS, f::F_NETWORK_LT),
    (net::LESS_EQUAL, f::F_NETWORK_LE),
    (net::GREATER, f::F_NETWORK_GT),
    (net::GREATER_EQUAL, f::F_NETWORK_GE),
    (net::SUB, f::F_NETWORK_SUB),
    (net::SUB_EQUAL, f::F_NETWORK_SUBEQ),
    (net::SUPER, f::F_NETWORK_SUP),
    (net::SUPER_EQUAL, f::F_NETWORK_SUPEQ),
];

/// An address of a few networks: some have the bits of the host, some are the networks and some are whole.
fn address(random: &mut Random) -> Inet {
    let mut byte = |limit: u32| random.below(limit) as u8;
    let mut value = if byte(3) == 0 {
        let mut address = [0; 16];
        address[..2].copy_from_slice(&[0x20, byte(2)]);
        (address[7], address[8], address[15]) = (byte(3), byte(255), byte(4));
        Inet::v6(address)
    } else {
        Inet::v4([10, byte(3), byte(8) << 5, byte(255)])
    };
    let most = u32::from(value.max_bits());
    value.bits = match byte(4) {
        0 => value.max_bits(),
        1 => most as u8 / 4,
        _ => byte(most + 1),
    };
    if byte(2) == 0 { value.network() } else { value }
}

#[test]
fn every_operator_of_networks_finds_its_rows() {
    let mut random = Random(23);
    let mut db = Db::with(&MemoryKv::new(), text_functions());
    let mut values: Vec<Option<Inet>> =
        (0..2500).map(|i| (i % 83 != 0).then(|| address(&mut random))).collect();
    values.extend(vec![Some(Inet::v4([10, 1, 2, 3])); 700]);
    let queries: Vec<Inet> =
        values.iter().flatten().step_by(311).copied().chain([address(&mut random)]).collect();
    let mut keys = Vec::new();
    for (strategy, function) in NETWORKS {
        for query in &queries {
            let condition = condition(1, strategy, INETOID, Some((*query).into()));
            keys.push(ScanKey { function, ..condition });
        }
    }
    let values: Vec<Option<Datum>> = values.into_iter().map(|v| v.map(Datum::from)).collect();
    for method in [GIST_AM_OID, SPGIST_AM_OID] {
        let of = table_by(&mut db, method, INETOID, values.clone(), INETOID);
        check(&mut db, of, &keys);
    }
}
