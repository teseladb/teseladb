use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_am::GIST_AM_OID;
use teseladb_rel_core::ids::pg_type::{BOXOID, CIRCLEOID, INT4OID, POINTOID};
use teseladb_rel_core::services::{ScanKey, ScanSpec, WriteOutcome};
use teseladb_rel_core::{Datum, FnTable, Oid, functions as f, states};

use crate::heap::Reader;
use crate::index::geometry::{Point, Rect, at_least, at_most, less, more, near};
use crate::index::tree;
use crate::key::default_class;
use crate::kv::memory::MemoryKv;
use crate::kv::{KvHandle, KvSource, ReadAt, ScanOpts, Span};
use crate::maintenance::sweep;
use crate::table::{Table, space_of};
use crate::testing::{Db, by, condition};

pub type Test = fn(&Rect, &Rect) -> bool;

fn sides(a: &Rect, b: &Rect, each: fn([f64; 2], [f64; 2]) -> bool) -> bool {
    (0..2).all(|i| each([a.low.at[i], a.high.at[i]], [b.low.at[i], b.high.at[i]]))
}

/// The operators of the boxes in the order of their strategies, with the name and the number of each function.
pub const OPERATORS: [(&str, Oid, Test); 12] = [
    ("box_left", f::F_BOX_LEFT, |a, b| less(a.high.at[0], b.low.at[0])),
    ("box_overleft", f::F_BOX_OVERLEFT, |a, b| at_most(a.high.at[0], b.high.at[0])),
    ("box_overlap", f::F_BOX_OVERLAP, |a, b| {
        sides(a, b, |a, b| at_most(a[0], b[1]) && at_most(b[0], a[1]))
    }),
    ("box_overright", f::F_BOX_OVERRIGHT, |a, b| at_least(a.low.at[0], b.low.at[0])),
    ("box_right", f::F_BOX_RIGHT, |a, b| more(a.low.at[0], b.high.at[0])),
    ("box_same", f::F_BOX_SAME, |a, b| sides(a, b, |a, b| near(a[0], b[0]) && near(a[1], b[1]))),
    ("box_contain", f::F_BOX_CONTAIN, |a, b| {
        sides(a, b, |a, b| at_least(a[1], b[1]) && at_most(a[0], b[0]))
    }),
    ("box_contained", f::F_BOX_CONTAINED, |a, b| {
        sides(b, a, |a, b| at_least(a[1], b[1]) && at_most(a[0], b[0]))
    }),
    ("box_overbelow", f::F_BOX_OVERBELOW, |a, b| at_most(a.high.at[1], b.high.at[1])),
    ("box_below", f::F_BOX_BELOW, |a, b| less(a.high.at[1], b.low.at[1])),
    ("box_above", f::F_BOX_ABOVE, |a, b| more(a.low.at[1], b.high.at[1])),
    ("box_overabove", f::F_BOX_OVERABOVE, |a, b| at_least(a.low.at[1], b.low.at[1])),
];

/// The operators of these types are of another crate: here is what the tests need of them.
pub fn functions() -> FnTable {
    macro_rules! operator {
        ($i:literal) => {
            (OPERATORS[$i].0, |_, c| {
                let test = OPERATORS[$i].2;
                Ok(Some(test(&Rect::read(c.arg(0)?)?, &Rect::read(c.arg(1)?)?).into()))
            })
        };
    }
    let mut table = FnTable::default();
    crate::register(&mut table);
    table.add(&[
        operator!(0),
        operator!(1),
        operator!(2),
        operator!(3),
        operator!(4),
        operator!(5),
        operator!(6),
        operator!(7),
        operator!(8),
        operator!(9),
        operator!(10),
        operator!(11),
        ("point_distance", |_, c| {
            let (a, b) = (Point::read(c.arg(0)?)?, Point::read(c.arg(1)?)?);
            Ok(Some((a.at[0] - b.at[0]).hypot(a.at[1] - b.at[1]).into()))
        }),
        ("dist_cpoint", |_, c| {
            let (around, point) = (Rect::of_circle(c.arg(0)?)?, Point::read(c.arg(1)?)?);
            Ok(Some(from_circle(&around, point).into()))
        }),
        ("circle_contain_pt", |_, c| {
            let (around, point) = (Rect::of_circle(c.arg(0)?)?, Point::read(c.arg(1)?)?);
            Ok(Some((from_circle(&around, point) == 0.0).into()))
        }),
    ]);
    table
}

fn from_circle(around: &Rect, point: Point) -> f64 {
    let middle = |i: usize| (around.high.at[i] + around.low.at[i]) / 2.0;
    let radius = around.high.at[0] - middle(0);
    ((middle(0) - point.at[0]).hypot(middle(1) - point.at[1]) - radius).max(0.0)
}

pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: u32) -> f64 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(limit)) as f64
    }

    pub fn point(&mut self) -> Point {
        Point { at: [self.below(1000), self.below(1000)] }
    }

    pub fn rect(&mut self) -> Rect {
        let low = self.point();
        let high = Point { at: [low.at[0] + self.below(40), low.at[1] + self.below(40)] };
        Rect { high, low }
    }
}

pub fn key(column: i16, strategy: u16, query: &Rect) -> ScanKey {
    let function = OPERATORS[usize::from(strategy) - 1].1;
    ScanKey { function, ..condition(column, strategy, BOXOID, Some(query.datum())) }
}

pub fn sorted(mut ids: Vec<i32>) -> Vec<i32> {
    ids.sort_unstable();
    ids
}

/// A table of boxes, and the boxes by their number.
struct Boxes {
    db: Db,
    table: Oid,
    index: Oid,
    boxes: Vec<(i32, Option<Rect>)>,
}

fn row(id: i32, rect: Option<Rect>) -> Vec<Option<Datum>> {
    vec![Some(id.into()), rect.map(|r| r.datum())]
}

fn boxes(kv: &MemoryKv, before: i32, after: i32) -> Boxes {
    let mut random = Random(11);
    let mut db = Db::with(kv, functions());
    let table = db.table(&[("id", INT4OID), ("b", BOXOID)], &["id"]);
    let boxes: Vec<_> =
        (1..=before + after).map(|id| (id, (id % 50 != 0).then(|| random.rect()))).collect();
    let rows = |part: &[(i32, Option<Rect>)]| part.iter().map(|(id, b)| row(*id, *b)).collect();
    let (first, last) = boxes.split_at(before as usize);
    db.rows(table, rows(first));
    let index = db.index_of((table, GIST_AM_OID), &[2], &[BOXOID]).unwrap();
    db.rows(table, rows(last));
    Boxes { db, table, index, boxes }
}

impl Boxes {
    /// Every operator finds what it finds one by one.
    fn check(&mut self) {
        let mut random = Random(5);
        for strategy in 1..=12 {
            for _ in 0..4 {
                let query = match strategy {
                    6 => self.boxes.iter().rev().find_map(|b| b.1).unwrap(),
                    7 => Rect { high: random.point(), ..Rect::default() },
                    _ => random.rect(),
                };
                let query = if strategy == 7 { Rect { low: query.high, ..query } } else { query };
                let query = if strategy == 8 {
                    Rect { high: Point { at: [900.0, 700.0] }, low: Point { at: [100.0, 50.0] } }
                } else {
                    query
                };
                let test = OPERATORS[strategy - 1].2;
                let met = |b: &&(i32, Option<Rect>)| b.1.is_some_and(|b| test(&b, &query));
                let wanted: Vec<i32> = self.boxes.iter().filter(met).map(|b| b.0).collect();
                let keys = vec![key(1, strategy as u16, &query)];
                let found = self.db.firsts(self.table, by(self.index, keys));
                assert_eq!(sorted(found), sorted(wanted), "{strategy}: {query:?}");
            }
        }
        for (strategy, null) in [(0, true), (1, false)] {
            let keys = vec![condition(1, strategy, BOXOID, None)];
            let found = self.db.firsts(self.table, by(self.index, keys));
            let wanted = self.boxes.iter().filter(|b| b.1.is_none() == null).map(|b| b.0);
            assert_eq!(sorted(found), sorted(wanted.collect()));
        }
        let found = self.db.firsts(self.table, by(self.index, vec![]));
        assert_eq!(sorted(found), sorted(self.boxes.iter().map(|b| b.0).collect()));
    }

    fn merge(&mut self) -> usize {
        self.db.begin();
        let count = self.merge_now();
        self.db.commit();
        count
    }

    fn merge_now(&mut self) -> usize {
        let rel = self.db.rel(self.table);
        let ranges = self.db.ranges.clone();
        let s = &mut self.db.kit.session;
        let source: Rc<dyn KvSource> = ranges;
        let (kv, at) = (source.kv(s).unwrap(), source.at(s).unwrap());
        let table = Table::open(s, &rel, &kv, at).unwrap();
        let index = table.indexes.iter().find(|i| i.oid == self.index).unwrap().clone();
        let reader = Reader { table, kv, at, columns: None, division: None };
        tree::merge(&source, s, &reader, &index, Some(1)).unwrap()
    }

    fn change(&mut self, id: i32, rect: Option<Rect>) {
        let found = self.db.all(self.table);
        let old = found.iter().find(|r| r.row.need(1).unwrap().as_i32().unwrap() == id).unwrap();
        self.db.begin();
        let outcome = self.db.update(self.table, &old.id, row(id, rect));
        assert!(matches!(outcome, WriteOutcome::Done(_)));
        self.db.commit();
        self.boxes.iter_mut().filter(|b| b.0 == id).for_each(|b| b.1 = rect);
    }

    fn remove(&mut self, id: i32) {
        let found = self.db.all(self.table);
        let old = found.iter().find(|r| r.row.need(1).unwrap().as_i32().unwrap() == id).unwrap();
        self.db.begin();
        self.db.delete(self.table, &old.id);
        self.db.commit();
        self.boxes.retain(|b| b.0 != id);
    }
}

fn keys(kv: &MemoryKv) -> usize {
    let at = ReadAt { mark: kv.now(), ..ReadAt::default() };
    let span = Span { start: vec![], end: vec![255] };
    let mut kv = kv.clone();
    let mut cursor = crate::kv::Kv::scan(&mut kv, span, at, ScanOpts::default()).unwrap();
    let mut count = 0;
    while cursor.next().unwrap().is_some() {
        count += 1;
    }
    count
}

#[test]
fn every_operator_of_boxes_finds_its_rows() {
    boxes(&MemoryKv::new(), 1500, 100).check();
    boxes(&MemoryKv::new(), 0, 60).check();
}

#[test]
fn a_changed_row_is_found_where_it_is_now() {
    let kv = MemoryKv::new();
    let mut t = boxes(&kv, 400, 40);
    let mut random = Random(77);
    let change = |t: &mut Boxes, random: &mut Random| {
        for id in [3, 90, 399, 420] {
            t.change(id, Some(random.rect()));
        }
    };
    change(&mut t, &mut random);
    t.change(7, None);
    t.remove(8);
    t.remove(430);
    t.check();
    // The loose entries go to a tree of their own, as the first is much larger.
    assert!(t.merge() > 40);
    t.check();
    change(&mut t, &mut random);
    t.remove(9);
    t.check();
    assert_eq!(t.merge(), 4);
    t.check();
    assert_eq!(t.merge(), 0);
    // Enough of them take the two small trees with theirs, which are freed.
    for id in 100..140 {
        t.change(id, Some(random.rect()));
    }
    assert_eq!(t.merge(), 40);
    t.check();
    let rel = t.db.rel(t.table);
    let before = keys(&kv);
    let space = space_of(&mut t.db.kit.session, &rel).unwrap();
    let handle: KvHandle = Rc::new(RefCell::new(kv.clone()));
    let at = ReadAt { mark: kv.now(), ..ReadAt::default() };
    assert_eq!(sweep(&handle, space.database, at).unwrap(), 2);
    assert!(keys(&kv) < before - 2, "{before}");
    t.check();
}

#[test]
fn a_reader_behind_a_merge_still_sees_its_rows() {
    let kv = MemoryKv::new();
    // Both sessions have the same tables in their catalogs.
    let mut writer = boxes(&kv, 0, 0);
    let mut reader = boxes(&kv, 0, 0);
    let mut random = Random(23);
    for id in 1..=300 {
        writer.boxes.push((id, Some(random.rect())));
    }
    let rows = writer.boxes.iter().map(|(id, b)| row(*id, *b)).collect();
    writer.db.rows(writer.table, rows);
    assert_eq!(writer.merge(), 300);
    writer.change(5, Some(random.rect()));
    reader.boxes.clone_from(&writer.boxes);
    reader.db.ranges.held.set(Some(kv.now()));
    reader.check();
    for id in 1..=40 {
        writer.change(id, Some(random.rect()));
    }
    writer.remove(50);
    assert_eq!(writer.merge(), 40);
    writer.check();
    reader.check();
    // Two merges at once: the second leaves it to the first.
    writer.change(60, None);
    reader.db.ranges.held.set(None);
    reader.boxes.clone_from(&writer.boxes);
    writer.change(61, None);
    reader.boxes.clone_from(&writer.boxes);
    writer.db.begin();
    assert_eq!(writer.merge_now(), 2);
    assert_eq!(reader.merge(), 0);
    reader.check();
    writer.db.rollback();
    writer.check();
    assert_eq!(reader.merge(), 2);
    writer.check();
}

/// An index that only has the boxes of its circles does not say how far they are, whether they are in its trees or not yet.
#[test]
fn distances_known_more_or_less_are_an_error_without_the_table() {
    for built in [true, false] {
        let mut db = Db::with(&MemoryKv::new(), functions());
        let t = db.table(&[("id", INT4OID), ("p", POINTOID), ("c", CIRCLEOID)], &["id"]);
        let circle = |x: f64| Datum::from([x, 5.0, 1.0].map(f64::to_le_bytes).concat());
        let row = |id: i32| {
            let x = f64::from(id);
            vec![Some(id.into()), Some(Point { at: [x, 5.0] }.datum()), Some(circle(x))]
        };
        let rows: Vec<_> = (1..=20).map(row).collect();
        if built {
            db.rows(t, rows.clone());
        }
        let points = db.index_of((t, GIST_AM_OID), &[2], &[BOXOID]).unwrap();
        let circles = db.index_of((t, GIST_AM_OID), &[3], &[BOXOID]).unwrap();
        if !built {
            db.rows(t, rows);
        }
        let from = Some(Point { at: [0.0, 5.0] }.datum());
        let of = |index, function, exact_order| {
            let order = ScanKey { function, ..condition(1, 15, POINTOID, from.clone()) };
            ScanSpec { order_by: vec![order], exact_order, ..by(index, vec![]) }
        };
        db.begin();
        for exact in [false, true] {
            let found = db.firsts(t, of(points, f::F_POINT_DISTANCE, exact));
            assert_eq!(found, (1..=20).collect::<Vec<_>>());
        }
        assert_eq!(db.firsts(t, of(circles, f::F_DIST_CPOINT, false)).len(), 20);
        let error = db.try_scan(t, of(circles, f::F_DIST_CPOINT, true)).unwrap_err();
        let text = "lossy distance functions are not supported in index-only scans";
        assert_eq!(
            (error.message.to_string().as_str(), error.code),
            (text, states::FEATURE_NOT_SUPPORTED)
        );
    }
}

/// Points, and circles that are far from them, from the nearest.
#[test]
fn the_nearest_come_first() {
    let mut random = Random(3);
    let mut db = Db::with(&MemoryKv::new(), functions());
    let columns = [("id", INT4OID), ("p", POINTOID), ("c", CIRCLEOID)];
    let t = db.table(&columns, &["id"]);
    let mut rows = Vec::new();
    for id in 1..=700 {
        let point = random.point();
        let circle = [random.below(1000), random.below(1000), random.below(30)];
        let circle: Vec<u8> = circle.iter().flat_map(|n| n.to_le_bytes()).collect();
        let circle = (id % 100 != 0).then(|| Datum::from(circle));
        rows.push(vec![Some(id.into()), Some(point.datum()), circle]);
    }
    let last = rows.split_off(600);
    db.rows(t, rows);
    let points = db.index_of((t, GIST_AM_OID), &[2], &[BOXOID]).unwrap();
    let circles = db.index_of((t, GIST_AM_OID), &[3], &[BOXOID]).unwrap();
    db.rows(t, last);
    let from = Point { at: [420.0, 310.0] };
    let all = db.all(t);
    for (index, column, function) in
        [(points, 2, f::F_POINT_DISTANCE), (circles, 3, f::F_DIST_CPOINT)]
    {
        let s = &mut db.kit.session;
        let mut wanted = Vec::new();
        for row in &all {
            let Some(value) = row.row.get(column) else { continue };
            let args = [Some(value.clone()), Some(from.datum())];
            wanted.push(s.call(function, Oid::INVALID, &args).unwrap().unwrap().as_f64().unwrap());
        }
        wanted.sort_by(f64::total_cmp);
        let order = ScanKey { function, ..condition(1, 15, POINTOID, Some(from.datum())) };
        let spec = ScanSpec { order_by: vec![order], ..by(index, vec![]) };
        let found = db.scan(t, spec);
        assert_eq!(found.len(), 700);
        let s = &mut db.kit.session;
        let mut distances = Vec::new();
        for row in &found[..wanted.len()] {
            // The nulls are after all of them.
            let args = [row.row.get(column).cloned(), Some(from.datum())];
            assert!(args[0].is_some());
            distances
                .push(s.call(function, Oid::INVALID, &args).unwrap().unwrap().as_f64().unwrap());
        }
        assert_eq!(distances, wanted);
    }
    // The points in a circle.
    let circle: Vec<u8> = [500.0_f64, 500.0, 120.0].iter().flat_map(|n| n.to_le_bytes()).collect();
    let around = Rect::of_circle(&circle.clone().into()).unwrap();
    let inside = |r: &&teseladb_rel_core::services::StoredRow| {
        from_circle(&around, Point::read(r.row.need(2).unwrap()).unwrap()) == 0.0
    };
    let wanted: Vec<i32> =
        all.iter().filter(inside).map(|r| r.row.need(1).unwrap().as_i32().unwrap()).collect();
    assert!(wanted.len() > 5);
    // Without loose entries, whose operator is not in the tests.
    db.begin();
    db.build(t, points).unwrap();
    db.commit();
    let key = condition(1, 68, CIRCLEOID, Some(circle.into()));
    assert_eq!(sorted(db.firsts(t, by(points, vec![key]))), wanted);
}

#[test]
fn two_columns_split_a_node_one_after_the_other() {
    let mut random = Random(9);
    let mut db = Db::with(&MemoryKv::new(), functions());
    let t = db.table(&[("id", INT4OID), ("a", BOXOID), ("b", BOXOID)], &["id"]);
    let same = random.rect();
    let mut kept = Vec::new();
    for id in 1..=900 {
        // The first column says little: a third is null and a third the same.
        let a = match id % 3 {
            0 => None,
            1 => Some(same),
            _ => Some(random.rect()),
        };
        let b = (id % 7 != 0).then(|| random.rect());
        kept.push((id, a, b));
    }
    let datum = |b: Option<Rect>| b.map(|b| b.datum());
    db.rows(
        t,
        kept.iter().map(|(i, a, b)| vec![Some((*i).into()), datum(*a), datum(*b)]).collect(),
    );
    let index = db.index_of((t, GIST_AM_OID), &[2, 3], &[BOXOID, BOXOID]).unwrap();
    let overlap = OPERATORS[2].2;
    let query = Rect { high: Point { at: [400.0, 600.0] }, low: Point { at: [200.0, 100.0] } };
    let mut find = |keys| sorted(db.firsts(t, by(index, keys)));
    let ids = |test: &dyn Fn(&Option<Rect>, &Option<Rect>) -> bool| -> Vec<i32> {
        kept.iter().filter(|k| test(&k.1, &k.2)).map(|k| k.0).collect()
    };
    let near = |b: &Option<Rect>| b.is_some_and(|b| overlap(&b, &query));
    assert_eq!(find(vec![key(2, 3, &query)]), ids(&|_, b| near(b)));
    let keys = vec![key(1, 6, &same), key(2, 3, &query)];
    assert_eq!(find(keys), ids(&|a, b| *a == Some(same) && near(b)));
    let keys = vec![condition(1, 0, BOXOID, None), key(2, 3, &query)];
    assert_eq!(find(keys), ids(&|a, b| a.is_none() && near(b)));
    assert_eq!(find(vec![condition(2, 0, BOXOID, None)]), ids(&|_, b| b.is_none()));
}

#[test]
fn boxes_that_overlap_are_excluded() {
    let mut t = boxes(&MemoryKv::new(), 0, 0);
    // `&&` of the boxes.
    let class = {
        let s = &mut t.db.kit.session;
        default_class(s, GIST_AM_OID, BOXOID).unwrap().unwrap()
    };
    t.db.exclude(t.table, t.index, (class, Oid(500)), true);
    let square = |x: f64| {
        let corner = |n: f64| Point { at: [x + n, x + n] };
        Some(Rect { high: corner(5.0), low: corner(0.0) })
    };
    t.db.rows(t.table, vec![row(1, square(0.0)), row(2, square(10.0)), row(3, None), row(4, None)]);
    for merged in [false, true] {
        if merged {
            assert_eq!(t.merge(), 4);
        }
        t.db.begin();
        let outcome = t.db.insert(t.table, row(5, square(3.0)));
        let WriteOutcome::Duplicate { index, existing: Some(existing) } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!((index, existing), (t.index, t.db.all(t.table)[0].id.clone()));
        t.db.rollback();
        t.db.begin();
        assert!(matches!(t.db.insert(t.table, row(5, square(20.0))), WriteOutcome::Done(_)));
        t.db.rollback();
    }
    // Rows already against it.
    t.db.exclude(t.table, t.index, (class, Oid(500)), false);
    t.db.rows(t.table, vec![row(6, square(1.0))]);
    t.db.begin();
    let error = t.db.build(t.table, t.index).unwrap_err();
    assert_eq!(error.code, states::EXCLUSION_VIOLATION);
}
