//! The statistics and the number of rows of each condition are those the reference server gives for a table of 2000 arrays.

use super::*;
use crate::info::rel::RelOptInfo;
use crate::info::{Root, State};
use crate::util::make::constant;
use teseladb_rel_core::ids::pg_type::{FLOAT4OID, INT4ARRAYOID, INT4OID};
use teseladb_rel_core::ids::{CacheId, pg_class};
use teseladb_rel_core::{PgFn, Row};
use teseladb_rel_nodes::{RTEKind, RTEPermissionInfo, RangeTblEntry, Var};
use teseladb_rel_testkit::{Kit, vector};

const ROWS: f64 = 2000.0;
const FREQUENCIES: [f32; 30] = [
    0.1105, 0.187, 0.352, 0.2115, 0.3045, 0.2315, 0.2515, 0.0725, 0.1585, 0.086, 0.248, 0.0505,
    0.103, 0.0495, 0.058, 0.0855, 0.0475, 0.0615, 0.027, 0.0165, 0.0585, 0.008, 0.011, 0.0125,
    0.0125, 0.006, 0.004, 0.0005, 0.352, 0.0,
];
/// How many times each number of elements is in the histogram, and the mean at the end.
const HISTOGRAM: [(f32, usize); 8] =
    [(0.0, 15), (1.0, 17), (2.0, 15), (3.0, 14), (4.0, 14), (5.0, 13), (6.0, 12), (2.825, 1)];
const FUNCTIONS: &[(&str, PgFn)] = &[
    ("btint4cmp", |_, c| Ok(Some((c.arg_i32(0)?.cmp(&c.arg_i32(1)?) as i32).into()))),
    ("arraycontsel", arraycontsel),
];

fn statistics(table: Oid) -> Row {
    let mut row = Row(vec![None; pg_statistic::NATTS_PG_STATISTIC as usize]);
    let mut set = |attnum: i16, value: Datum| row.0[attnum as usize - 1] = Some(value);
    set(pg_statistic::STARELID, table.into());
    set(pg_statistic::STAATTNUM, 1i16.into());
    set(pg_statistic::STAINHERIT, false.into());
    set(pg_statistic::STANULLFRAC, 0f32.into());
    set(pg_statistic::STAWIDTH, 31.into());
    set(pg_statistic::STADISTINCT, (-0.2175f32).into());
    for slot in 0..5 {
        set(pg_statistic::STAKIND1 + slot, 0i16.into());
        set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
        set(pg_statistic::STACOLL1 + slot, Oid::INVALID.into());
    }
    let elements: Vec<i32> = (0..27).collect();
    let histogram: Vec<f32> =
        HISTOGRAM.iter().flat_map(|(value, times)| vec![*value; *times]).collect();
    set(pg_statistic::STAKIND1, (pg_statistic::STATISTIC_KIND_MCELEM as i16).into());
    set(pg_statistic::STAVALUES1, vector(INT4OID, &elements));
    set(pg_statistic::STANUMBERS1, vector(FLOAT4OID, &FREQUENCIES));
    set(pg_statistic::STAKIND1 + 1, (pg_statistic::STATISTIC_KIND_DECHIST as i16).into());
    set(pg_statistic::STANUMBERS1 + 1, vector(FLOAT4OID, &histogram));
    row
}

/// A table with one column of arrays, and the column.
fn planner(kit: &mut Kit, st: &mut State, with_statistics: bool) -> (RootId, Node) {
    let table = kit.table("arr", &[("a", INT4ARRAYOID)], &[]);
    let s = &mut kit.session;
    if with_statistics {
        let catalog = s.catalog();
        catalog.insert(s, pg_statistic::STATISTIC_RELATION_ID, statistics(table)).unwrap();
        assert!(
            s.lookup(CacheId::Statrelattinh, &[table.into(), 1i16.into(), false.into()])
                .unwrap()
                .is_some()
        );
    }
    let mut root = Root::default();
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table,
        relkind: pg_class::RELKIND_RELATION,
        perminfoindex: 1,
        ..RangeTblEntry::default()
    };
    root.parse.rtable = vec![entry.into()];
    let info = RTEPermissionInfo { relid: table, ..RTEPermissionInfo::default() };
    root.parse.rteperminfos = vec![info.into()];
    let rel = RelOptInfo {
        relid: 1,
        tuples: ROWS,
        relids: [1].into_iter().collect(),
        ..RelOptInfo::default()
    };
    let rel = st.add_rel(rel);
    root.simple_rels = vec![None, Some(rel)];
    let var = Var { varno: 1, varattno: 1, vartype: INT4ARRAYOID, vartypmod: -1, ..Var::default() };
    (st.add_root(root), var.into())
}

fn array(kit: &mut Kit, values: &[i32]) -> Node {
    constant(&mut kit.session, INT4ARRAYOID, -1, Oid::INVALID, Some(vector(INT4OID, values)))
        .unwrap()
        .into()
}

/// The rows a condition keeps, through the function of the operator.
fn rows(operator: Oid, column_left: bool, values: &[i32], with_statistics: bool) -> f64 {
    let mut kit = Kit::new(FUNCTIONS);
    let mut st = State::default();
    let (root, column) = planner(&mut kit, &mut st, with_statistics);
    let other = array(&mut kit, values);
    let args = if column_left { vec![column, other] } else { vec![other, column] };
    let args = EstimateArgs {
        root,
        operator,
        collation: Oid::INVALID,
        args,
        var_relid: 0,
        jointype: teseladb_rel_nodes::JoinType::JoinInner,
        sjinfo: None,
    };
    let function = teseladb_rel_core::functions::F_ARRAYCONTSEL;
    let p = &mut Planner { s: &mut kit.session, st: &mut st };
    let selec = super::super::call_estimator(p, function, args, "restriction").unwrap();
    super::super::clamp_row_est(selec * ROWS)
}

#[test]
fn containment_keeps_the_rows_the_reference_says() {
    let cases: [(Oid, bool, &[i32], f64); 7] = [
        (CONTAINS, true, &[1], 374.0),
        (CONTAINS, true, &[3, 1, 3], 79.0),
        (OVERLAP, true, &[1, 2], 946.0),
        (OVERLAP, true, &[100], 1.0),
        (CONTAINED, true, &[1, 2, 3, 4, 0, 100], 512.0),
        (CONTAINED, true, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 1094.0),
        (CONTAINS, false, &[0, 1, 2, 3], 432.0),
    ];
    for (operator, left, values, expected) in cases {
        assert_eq!(rows(operator, left, values, true), expected, "{operator} {values:?}");
    }
}

#[test]
fn without_statistics_each_element_is_as_common_as_the_default() {
    assert_eq!(rows(CONTAINS, true, &[1], false), 10.0);
    assert_eq!(rows(OVERLAP, true, &[1, 2], false), 20.0);
    assert_eq!(rows(CONTAINED, true, &[1, 2], false), 10.0);
}

#[test]
fn a_constant_compared_with_the_elements_of_a_column() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut st = State::default();
    let (root, column) = planner(&mut kit, &mut st, true);
    let two: Node =
        constant(&mut kit.session, INT4OID, -1, Oid::INVALID, Some(2.into())).unwrap().into();
    let p = &mut Planner { s: &mut kit.session, st: &mut st };
    let mut kept = |how| {
        let sides = (&two, &column);
        scalararraysel_containment(p, root, sides, INT4OID, how, 0).unwrap().map(|n| n * ROWS)
    };
    let near = |n: Option<f64>, expected: f64| (n.unwrap().round() - expected).abs() < 0.5;
    assert!(near(kept((true, true)), 704.0));
    assert!(near(kept((false, false)), 1296.0));
}

#[test]
fn a_function_called_by_a_client_says_so() {
    let mut kit = Kit::new(FUNCTIONS);
    let function = teseladb_rel_core::functions::F_ARRAYCONTSEL;
    let args = [Some(true.into()), Some(OVERLAP.into()), Some(true.into()), Some(0.into())];
    let error = kit.session.call(function, Oid::INVALID, &args).unwrap_err();
    assert_eq!(error.message, "arraycontsel called outside the planner");
}
