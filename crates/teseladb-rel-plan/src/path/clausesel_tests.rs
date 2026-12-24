//! The statistics and the number of rows of each condition are those the reference server gives for a table of 4000 rows.

use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::{pg_class, pg_statistic, pg_type as t};
use teseladb_rel_core::{Datum, Oid, PgFn, Row};
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, BoolTestType, BooleanTest, Node, NullTest, NullTestType, OpExpr,
    RTEKind, RTEPermissionInfo, RangeTblEntry, RowCompareExpr, ScalarArrayOpExpr, Var,
};
use teseladb_rel_testkit::{Kit, vector};

use super::clausesel::{Within, clause_selectivity};
use crate::info::rel::RelOptInfo;
use crate::info::{Planner, Root, RootId, State};
use crate::selfuncs::{FUNCTIONS, clamp_row_est};
use crate::util::make::constant;

const ROWS: f64 = 4000.0;
const C_COLLATION: Oid = Oid(950);
const DAY: i64 = 86_400_000_000;
/// The days from 2000-01-01 to 2020-01-01.
const FIRST_DAY: i64 = 7305;

const EQ: Oid = Oid(96);
const LT: Oid = Oid(97);
const GT: Oid = Oid(521);
const LE: Oid = Oid(523);
const GE: Oid = Oid(525);
const NE: Oid = Oid(518);
const TEXT_EQ: Oid = Oid(98);
const TEXT_LT: Oid = Oid(664);
const TEXT_GE: Oid = Oid(667);
const TIMESTAMP_LT: Oid = Oid(2062);

macro_rules! compare {
    ($arg:ident, $op:tt) => {
        |_, c| Ok(Some((c.$arg(0)? $op c.$arg(1)?).into()))
    };
}

const COMPARISONS: &[(&str, PgFn)] = &[
    ("int4eq", compare!(arg_i32, ==)),
    ("int4lt", compare!(arg_i32, <)),
    ("int4le", compare!(arg_i32, <=)),
    ("int4gt", compare!(arg_i32, >)),
    ("int4ge", compare!(arg_i32, >=)),
    ("booleq", compare!(arg_bool, ==)),
    ("texteq", compare!(arg_str, ==)),
    ("text_lt", compare!(arg_str, <)),
    ("text_ge", compare!(arg_str, >=)),
    ("timestamp_lt", compare!(arg_i64, <)),
];

struct Column {
    attnum: i16,
    of: Oid,
    nulls: f32,
    distinct: f32,
    /// The operators `=` and `<`.
    ops: (Oid, Oid),
    common: Vec<(Datum, f32)>,
    histogram: Vec<Datum>,
}

fn statistics(table: Oid, column: Column) -> Row {
    let mut row = Row(vec![None; pg_statistic::NATTS_PG_STATISTIC as usize]);
    let mut set = |attnum: i16, value: Datum| row.0[attnum as usize - 1] = Some(value);
    let collation = if column.of == t::TEXTOID { C_COLLATION } else { Oid::INVALID };
    set(pg_statistic::STARELID, table.into());
    set(pg_statistic::STAATTNUM, column.attnum.into());
    set(pg_statistic::STAINHERIT, false.into());
    set(pg_statistic::STANULLFRAC, column.nulls.into());
    set(pg_statistic::STAWIDTH, 4.into());
    set(pg_statistic::STADISTINCT, column.distinct.into());
    for slot in 0..5 {
        set(pg_statistic::STAKIND1 + slot, 0i16.into());
        set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
        set(pg_statistic::STACOLL1 + slot, collation.into());
    }
    let (values, numbers): (Vec<Datum>, Vec<f32>) = column.common.into_iter().unzip();
    set(pg_statistic::STAKIND1, (pg_statistic::STATISTIC_KIND_MCV as i16).into());
    set(pg_statistic::STAOP1, column.ops.0.into());
    set(pg_statistic::STAVALUES1, array(column.of, &values));
    set(pg_statistic::STANUMBERS1, vector(t::FLOAT4OID, &numbers));
    if !column.histogram.is_empty() {
        set(pg_statistic::STAKIND2, (pg_statistic::STATISTIC_KIND_HISTOGRAM as i16).into());
        set(pg_statistic::STAOP2, column.ops.1.into());
        set(pg_statistic::STAVALUES2, array(column.of, &column.histogram));
    }
    row
}

fn array(of: Oid, values: &[Datum]) -> Datum {
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(of).unwrap();
    let values = values.iter().cloned().map(Some).collect();
    teseladb_rel_core::array::Array::vector(of, values).to_datum(layout).unwrap()
}

fn text(n: i32) -> Datum {
    format!("k{n:03}").into()
}

fn moment(days: i64) -> Datum {
    Datum::Int8((FIRST_DAY + days) * DAY)
}

fn columns() -> [Column; 4] {
    let ints = |of: &[i32]| of.iter().map(|v| Datum::from(*v)).collect::<Vec<_>>();
    let common = ints(&[7, 1, 3, 4, 5, 6, 8, 9, 11, 13]);
    let number = |i: usize| if i == 0 { 0.2 } else { 0.001 };
    let bounds = [10, 58, 107, 156, 205, 254, 303, 352, 401, 450, 499];
    let days = [0, 45, 80, 116, 151, 186, 222, 257, 292, 328, 364];
    [
        Column {
            attnum: 1,
            of: t::INT4OID,
            nulls: 0.1,
            distinct: -0.17525,
            ops: (EQ, LT),
            common: common.into_iter().enumerate().map(|(i, v)| (v, number(i))).collect(),
            histogram: ints(&[14, 113, 211, 309, 408, 506, 605, 704, 803, 901, 999]),
        },
        Column {
            attnum: 2,
            of: t::BOOLOID,
            nulls: 0.14275,
            distinct: 2.0,
            ops: (Oid(91), Oid(58)),
            common: vec![(false.into(), 0.5715), (true.into(), 0.28575)],
            histogram: Vec::new(),
        },
        Column {
            attnum: 3,
            of: t::TEXTOID,
            nulls: 0.0,
            distinct: -0.125,
            ops: (TEXT_EQ, TEXT_LT),
            common: (0..10).map(|n| (text(n), 0.002)).collect(),
            histogram: bounds.map(text).to_vec(),
        },
        Column {
            attnum: 4,
            of: t::TIMESTAMPOID,
            nulls: 0.0,
            distinct: 365.0,
            ops: (Oid(2060), TIMESTAMP_LT),
            common: (1..11).map(|n| (moment(n), 0.00275)).collect(),
            histogram: days.map(moment).to_vec(),
        },
    ]
}

fn planner(kit: &mut Kit, st: &mut State) -> RootId {
    let columns = [("a", t::INT4OID), ("b", t::BOOLOID), ("c", t::TEXTOID), ("d", t::TIMESTAMPOID)];
    let table = kit.table("num", &columns, &[]);
    let s = &mut kit.session;
    for column in self::columns() {
        let catalog = s.catalog();
        let row = statistics(table, column);
        catalog.insert(s, pg_statistic::STATISTIC_RELATION_ID, row).unwrap();
    }
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table,
        relkind: pg_class::RELKIND_RELATION,
        perminfoindex: 1,
        ..RangeTblEntry::default()
    };
    let info = RTEPermissionInfo { relid: table, ..RTEPermissionInfo::default() };
    let mut root = Root::default();
    root.parse.rtable = vec![entry.into()];
    root.parse.rteperminfos = vec![info.into()];
    let rel = RelOptInfo {
        relid: 1,
        tuples: ROWS,
        relids: [1].into_iter().collect(),
        ..RelOptInfo::default()
    };
    root.simple_rels = vec![None, Some(st.add_rel(rel))];
    st.add_root(root)
}

fn column(attno: i16) -> Node {
    let (vartype, varcollid) = match attno {
        1 => (t::INT4OID, Oid::INVALID),
        2 => (t::BOOLOID, Oid::INVALID),
        3 => (t::TEXTOID, C_COLLATION),
        _ => (t::TIMESTAMPOID, Oid::INVALID),
    };
    Var { varno: 1, varattno: attno, vartype, vartypmod: -1, varcollid, ..Var::default() }.into()
}

fn value(kit: &mut Kit, of: Oid, value: impl Into<Datum>) -> Node {
    constant(&mut kit.session, of, -1, Oid::INVALID, Some(value.into())).unwrap().into()
}

fn op(opno: Oid, left: Node, right: Node) -> Node {
    let text = matches!(opno, TEXT_EQ | TEXT_LT | TEXT_GE);
    OpExpr {
        opno,
        opresulttype: t::BOOLOID,
        inputcollid: if text { C_COLLATION } else { Oid::INVALID },
        args: vec![left, right],
        ..OpExpr::default()
    }
    .into()
}

fn logic(boolop: BoolExprType, args: Vec<Node>) -> Node {
    BoolExpr { boolop, args, ..BoolExpr::default() }.into()
}

/// The rows a condition keeps.
fn rows(make: impl FnOnce(&mut Kit) -> Node) -> f64 {
    let functions: Vec<_> = COMPARISONS.iter().chain(FUNCTIONS).copied().collect();
    let mut kit = Kit::new(&functions);
    *kit.session.slot::<SortKeys>() = SortKeys(|_, _, _| Ok(SortKey::Bytes));
    let mut st = State::default();
    let root = planner(&mut kit, &mut st);
    let clause = make(&mut kit);
    let p = &mut Planner { s: &mut kit.session, st: &mut st };
    clamp_row_est(clause_selectivity(p, root, &clause, Within::SCAN).unwrap() * ROWS)
}

#[test]
fn a_comparison_keeps_the_rows_the_reference_says() {
    let cases = [
        (EQ, 7, 800.0),
        (EQ, 12, 4.0),
        (NE, 7, 2800.0),
        (LT, 300, 1636.0),
        (LE, 300, 1640.0),
        (GT, 300, 1960.0),
        (GE, 990, 29.0),
    ];
    for (opno, number, expected) in cases {
        let found = rows(|kit| op(opno, column(1), value(kit, t::INT4OID, number)));
        assert_eq!(found, expected, "{opno} {number}");
    }
    let turned = rows(|kit| op(GT, value(kit, t::INT4OID, 300), column(1)));
    assert_eq!(turned, 1636.0);
}

#[test]
fn strings_and_moments_have_a_place_in_the_histogram() {
    for (opno, number, expected) in
        [(TEXT_EQ, 100, 8.0), (TEXT_LT, 100, 855.0), (TEXT_GE, 433, 554.0)]
    {
        let found = rows(|kit| op(opno, column(3), value(kit, t::TEXTOID, text(number))));
        assert_eq!(found, expected, "{opno} {number}");
    }
    // 2020-03-15 12:00.
    let noon = Datum::Int8((FIRST_DAY + 74) * DAY + DAY / 2);
    let found = rows(|kit| op(TIMESTAMP_LT, column(4), value(kit, t::TIMESTAMPOID, noon)));
    assert_eq!(found, 816.0);
}

#[test]
fn conditions_go_together_as_in_the_reference() {
    let range = rows(|kit| {
        let low = op(GT, column(1), value(kit, t::INT4OID, 100));
        let high = op(LT, column(1), value(kit, t::INT4OID, 200));
        logic(BoolExprType::AndExpr, vec![low, high])
    });
    assert_eq!(range, 277.0);
    let either = rows(|kit| {
        let one = op(EQ, column(1), value(kit, t::INT4OID, 7));
        let other = op(GT, column(1), value(kit, t::INT4OID, 500));
        logic(BoolExprType::OrExpr, vec![one, other])
    });
    assert_eq!(either, 1919.0);
    let first = rows(|kit| {
        let compare = RowCompareExpr {
            opnos: vec![Node::OidItem(LT), Node::OidItem(TEXT_LT)],
            inputcollids: vec![Node::OidItem(Oid::INVALID), Node::OidItem(C_COLLATION)],
            largs: vec![column(1), column(3)],
            rargs: vec![value(kit, t::INT4OID, 300), value(kit, t::TEXTOID, "k")],
            ..RowCompareExpr::default()
        };
        compare.into()
    });
    assert_eq!(first, 1636.0);
}

#[test]
fn a_list_of_values_is_of_rows_that_are_apart() {
    for (opno, use_or, expected) in [(EQ, true, 808.0), (NE, false, 1992.0)] {
        let found = rows(|kit| {
            let list = vector(t::INT4OID, &[7, 12, 13]);
            let args = vec![column(1), value(kit, t::INT4ARRAYOID, list)];
            ScalarArrayOpExpr { opno, use_or, args, ..ScalarArrayOpExpr::default() }.into()
        });
        assert_eq!(found, expected, "{opno}");
    }
}

#[test]
fn nulls_and_booleans_are_counted_apart() {
    for (nulltesttype, expected) in
        [(NullTestType::IsNull, 400.0), (NullTestType::IsNotNull, 3600.0)]
    {
        let test = NullTest { arg: Some(column(1)), nulltesttype, ..NullTest::default() };
        assert_eq!(rows(|_| test.into()), expected);
    }
    assert_eq!(rows(|_| column(2)), 1143.0);
    assert_eq!(rows(|_| logic(BoolExprType::NotExpr, vec![column(2)])), 2857.0);
    let tests = [
        (BoolTestType::IsTrue, 1143.0),
        (BoolTestType::IsNotTrue, 2857.0),
        (BoolTestType::IsFalse, 2286.0),
        (BoolTestType::IsUnknown, 571.0),
    ];
    for (booltesttype, expected) in tests {
        let test = BooleanTest { arg: Some(column(2)), booltesttype, ..BooleanTest::default() };
        assert_eq!(rows(|_| test.into()), expected, "{booltesttype:?}");
    }
}

#[test]
fn two_columns_are_compared_without_statistics() {
    // The reference has a conversion of the other column, which has no statistics either.
    assert_eq!(rows(|_| op(LT, column(1), column(1))), 1333.0);
    assert_eq!(rows(|_| op(EQ, column(1), column(1))), 20.0);
}
