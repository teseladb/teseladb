//! The same plans by rows and by columns.

use std::rc::Rc;

use teseladb_rel_core::array::Array as SqlArray;
use teseladb_rel_core::ids::{pg_aggregate, pg_collation, pg_language, pg_proc, pg_type as t};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{Datum, FnTable, Oid, Row, SqlResult, functions as f, states};
use teseladb_rel_nodes::instrument::{Detail, NodeReport, SortMethod};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    Agg, AggStrategy, Aggref, Append, Bitmapset, BoolExpr, BoolExprType, BoolTestType, BooleanTest,
    Const, FuncExpr, Hash, HashJoin, Join, JoinType, Limit, NestLoop, NestLoopParam, Node,
    NullTest, NullTestType, OpExpr, Plan, PlannedStmt, ScalarArrayOpExpr, Scan, SeqScan, Sort,
    TargetEntry, Var,
};
use teseladb_rel_testkit::{ByColumns, Kit};

use super::allowed::TRANSITIONS;
use super::{by_columns, vectorizes};
use crate::execute;
use crate::instrument::tests::{COUNTS, counts, measured};
use crate::node::sort_tests::{INNER, OUTER, statement};
use crate::node::tests::{param, plan};

/// How many times a part by columns left its work to the rows.
#[derive(Default)]
pub(super) struct Failed(pub u32);

pub(super) fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    let mut kit = Kit::with_table(table);
    teseladb_rel_types::prepare(&mut kit.session);
    kit
}

pub(super) fn shown(value: Option<&Datum>) -> String {
    match value {
        Some(Datum::Float8(v)) if v.is_nan() => "NaN".into(),
        Some(Datum::Float4(v)) if v.is_nan() => "NaN".into(),
        other => format!("{other:?}"),
    }
}

/// The rows of a catalog whose function in the column `source` is one of the list.
pub(super) fn builtin(kit: &mut Kit, name: &str) -> Vec<(Oid, Rc<Row>)> {
    let s = &mut kit.session;
    let of = [(pg_proc::PROSRC, Datum::text(name))];
    let rows = s.catalog().scan(s, pg_proc::PROCEDURE_RELATION_ID, &of).unwrap();
    let internal =
        |row: &Rc<Row>| row.oid(pg_proc::PROLANG).unwrap() == pg_language::INTERNALLANGUAGE_ID;
    rows.into_iter().filter(internal).map(|r| (r.oid(pg_proc::OID).unwrap(), r)).collect()
}

const ROWS: i32 = 20_000;

/// `t (id integer, g smallint, n bigint, x double precision, name text, day date, yes boolean, k integer)` with nulls.
fn table(kit: &mut Kit, name: &str, rows: i32) -> Oid {
    let columns = [
        ("id", t::INT4OID),
        ("g", t::INT2OID),
        ("n", t::INT8OID),
        ("x", t::FLOAT8OID),
        ("name", t::TEXTOID),
        ("day", t::DATEOID),
        ("yes", t::BOOLOID),
        ("k", t::INT4OID),
    ];
    let table = kit.table(name, &columns, &[]);
    let mut all = Vec::new();
    for i in 0..rows {
        let mixed = (i as u32).wrapping_mul(0x9e37_79b9) >> 7;
        let some = |every: u32, v: Datum| (!mixed.is_multiple_of(every)).then_some(v);
        all.push(vec![
            Some(i.into()),
            some(17, Datum::Int2((mixed % 23) as i16 - 5)),
            some(13, Datum::Int8(i64::from(mixed) * 1_000_003 - (1 << 40))),
            some(19, Datum::Float8([0.0, -0.0, f64::NAN, 1.5, f64::from(i)][mixed as usize % 5])),
            some(11, Datum::text(format!("name {}", mixed % 97))),
            some(7, Datum::Int4(mixed as i32 % 400)),
            some(5, mixed.is_multiple_of(3).into()),
            some(29, Datum::Int4(mixed as i32 % 900)),
        ]);
    }
    kit.rows(table, all);
    table
}

const TYPES: [Oid; 8] = [
    t::INT4OID,
    t::INT2OID,
    t::INT8OID,
    t::FLOAT8OID,
    t::TEXTOID,
    t::DATEOID,
    t::BOOLOID,
    t::INT4OID,
];
const ID: i16 = 1;
const G: i16 = 2;
const N: i16 = 3;
const X: i16 = 4;
const NAME: i16 = 5;
const DAY: i16 = 6;
const YES: i16 = 7;
const K: i16 = 8;

fn typed(varno: i32, varattno: i16, vartype: Oid) -> Node {
    Var { varno, varattno, vartype, vartypmod: -1, ..Default::default() }.into()
}

/// A column of the first table.
fn col(column: i16) -> Node {
    typed(1, column, TYPES[column as usize - 1])
}

fn constant(consttype: Oid, value: impl Into<Datum>) -> Node {
    let constvalue = Some(value.into());
    Const { consttype, consttypmod: -1, constvalue, ..Default::default() }.into()
}

fn int(value: i32) -> Node {
    constant(t::INT4OID, value)
}

fn function(funcid: Oid, funcresulttype: Oid, args: Vec<Node>) -> Node {
    FuncExpr { funcid, funcresulttype, args, inputcollid: C, ..Default::default() }.into()
}

const C: Oid = pg_collation::C_COLLATION_OID;

/// An operator with its function.
fn operator(opno: u32, opfuncid: Oid, args: Vec<Node>) -> Node {
    let opresulttype = t::BOOLOID;
    OpExpr { opno: Oid(opno), opfuncid, opresulttype, args, inputcollid: C, ..Default::default() }
        .into()
}

fn less(a: Node, b: Node) -> Node {
    operator(97, f::F_INT4LT, vec![a, b])
}

fn scan(number: u32, qual: Vec<Node>, list: Vec<Node>) -> Node {
    SeqScan { scan: Scan { plan: Plan { qual, ..plan(list) }, scanrelid: number } }.into()
}

/// The columns a child gives, as its parent reads them.
fn given(of: &[i16]) -> Vec<Node> {
    let each = |(i, c): (usize, &i16)| typed(OUTER, i as i16 + 1, TYPES[*c as usize - 1]);
    of.iter().enumerate().map(each).collect()
}

fn aggregate(function: Oid, number: i32, arg: Option<Node>, types: [Oid; 2]) -> Aggref {
    let entry = |expr| TargetEntry { expr: Some(expr), resno: 1, ..Default::default() }.into();
    Aggref {
        aggfnoid: function,
        aggtype: types[0],
        aggtranstype: types[1],
        aggargtypes: arg.iter().map(|_| Node::OidItem(types[0])).collect(),
        aggstar: arg.is_none(),
        args: arg.into_iter().map(entry).collect(),
        aggkind: pg_aggregate::AGGKIND_NORMAL,
        aggno: number,
        aggtransno: number,
        ..Default::default()
    }
}

fn grouped(child: Node, by: &[(i16, u32)], list: Vec<Node>, qual: Vec<Node>) -> Node {
    let strategy = if by.is_empty() { AggStrategy::AggPlain } else { AggStrategy::AggHashed };
    Agg {
        plan: Plan { lefttree: Some(child), qual, ..plan(list) },
        aggstrategy: strategy,
        num_cols: by.len() as i32,
        grp_col_idx: by.iter().map(|b| b.0).collect(),
        grp_operators: by.iter().map(|b| Oid(b.1)).collect(),
        grp_collations: vec![C; by.len()],
        num_groups: 100.0,
        ..Default::default()
    }
    .into()
}

fn answer(kit: &mut Kit, stmt: PlannedStmt) -> SqlResult<Vec<String>> {
    let s = &mut kit.session;
    let mut running = execute(s, stmt.into(), Rc::new([]))?;
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    let row = |r: &Row| r.0.iter().map(|v| shown(v.as_ref())).collect::<Vec<_>>().join(",");
    Ok(dest.rows.iter().map(row).collect())
}

/// Runs a plan by rows and by columns, from rows and from columns of the store, with and without memory. Gives its rows.
fn both(kit: &mut Kit, tables: &[Oid], tree: &Node, ordered: bool) -> Vec<String> {
    let order = |mut rows: Vec<String>| {
        if !ordered {
            rows.sort();
        }
        rows
    };
    let expected = order(answer(kit, statement(tables, tree.clone(), 0)).unwrap());
    assert!(vectorizes(&mut kit.session, tree).unwrap(), "it is not a part by columns");
    let columns = by_columns(tree.clone(), 100).unwrap();
    for store in [false, true] {
        for work_mem in ["65536", "64"] {
            kit.session.guc.set("work_mem", work_mem);
            kit.session.slot::<ByColumns>().0 = store;
            kit.session.slot::<Failed>().0 = 0;
            let got = order(answer(kit, statement(tables, columns.clone(), 0)).unwrap());
            assert_eq!(got.len(), expected.len(), "store {store} work_mem {work_mem}");
            let differs = got.iter().zip(&expected).find(|(a, b)| a != b);
            assert_eq!(differs, None, "store {store} work_mem {work_mem}");
            assert_eq!(kit.session.slot::<Failed>().0, 0, "it failed and ran by rows");
        }
    }
    kit.session.guc.set("work_mem", "4096");
    kit.session.slot::<ByColumns>().0 = false;
    expected
}

#[test]
fn a_scan_with_conditions_and_expressions() {
    let kit = &mut kit();
    let table = table(kit, "t", ROWS);
    let list = vec![
        col(ID),
        function(f::F_INT4PL, t::INT4OID, vec![col(K), int(1)]),
        function(f::F_FLOAT8_INT4, t::FLOAT8OID, vec![col(ID)]),
        col(NAME),
        NullTest { arg: Some(col(YES)), nulltesttype: NullTestType::IsNull, ..Default::default() }
            .into(),
        int(7),
    ];
    let not = |arg| {
        BoolExpr { boolop: BoolExprType::NotExpr, args: vec![arg], ..Default::default() }.into()
    };
    let either = BoolExpr {
        boolop: BoolExprType::OrExpr,
        args: vec![
            col(YES),
            less(col(K), int(300)),
            operator(
                664,
                f::F_TEXT_LT,
                vec![col(NAME), constant(t::TEXTOID, Datum::text("name 5"))],
            ),
        ],
        ..Default::default()
    };
    let quals: Vec<Node> = vec![less(col(ID), int(15_000)), either.into()];
    let rows = both(kit, &[table], &scan(1, quals.clone(), list), true);
    assert!(rows.len() > 8192);
    for test in [
        BoolTestType::IsTrue,
        BoolTestType::IsNotTrue,
        BoolTestType::IsFalse,
        BoolTestType::IsNotFalse,
        BoolTestType::IsUnknown,
        BoolTestType::IsNotUnknown,
    ] {
        let arg = Some(less(col(K), int(500)));
        let qual = BooleanTest { arg, booltesttype: test, ..Default::default() };
        both(kit, &[table], &scan(1, vec![qual.into()], vec![col(ID)]), true);
    }
    // Floats: the zeros are equal and so are the NaN.
    for (number, of) in [(670, f::F_FLOAT8EQ), (672, f::F_FLOAT8LT), (675, f::F_FLOAT8GE)] {
        for value in [0.0, f64::NAN] {
            let qual = operator(number, of, vec![col(X), constant(t::FLOAT8OID, value)]);
            both(kit, &[table], &scan(1, vec![qual], vec![col(ID), col(X)]), true);
        }
    }
    both(kit, &[table], &scan(1, vec![not(less(col(K), int(300)))], vec![col(ID)]), true);
    // No rows, and no columns.
    assert_eq!(
        both(kit, &[table], &scan(1, vec![less(col(ID), int(0))], vec![col(ID)]), true).len(),
        0
    );
    let quals = vec![less(col(ID), int(3))];
    assert_eq!(both(kit, &[table], &scan(1, quals, vec![]), true), ["", "", ""]);
}

#[test]
fn any_and_all_of_the_elements_of_an_array() {
    let kit = &mut kit();
    let table = table(kit, "t", 2000);
    let layout = kit.session.type_info(t::INT4OID).unwrap().layout;
    for values in [vec![Some(1), Some(5)], vec![Some(1), None], vec![]] {
        let values = values.into_iter().map(|v: Option<i32>| v.map(Datum::from)).collect();
        let array = SqlArray::vector(t::INT4OID, values).to_datum(layout).unwrap();
        for (use_or, opno, opfuncid) in [(true, 96, f::F_INT4EQ), (false, 518, f::F_INT4NE)] {
            let qual = ScalarArrayOpExpr {
                opno: Oid(opno),
                opfuncid,
                use_or,
                args: vec![col(K), constant(t::INT4ARRAYOID, array.clone())],
                ..Default::default()
            };
            both(kit, &[table], &scan(1, vec![], vec![col(ID), qual.into()]), true);
        }
    }
}

#[test]
fn the_aggregates_of_the_list() {
    let kit = &mut kit();
    let table = table(kit, "t", ROWS);
    let mut seen = Vec::new();
    for transition in TRANSITIONS {
        for (function, _) in builtin(kit, transition.name) {
            let s = &mut kit.session;
            let of = [(pg_aggregate::AGGTRANSFN, function.into())];
            let rows = s.catalog().scan(s, pg_aggregate::AGGREGATE_RELATION_ID, &of).unwrap();
            for row in rows {
                let aggregated = row.oid(pg_aggregate::AGGFNOID).unwrap();
                let state = row.oid(pg_aggregate::AGGTRANSTYPE).unwrap();
                let call = s.function(aggregated).unwrap();
                // The table has a column of each way to hold a value, but the identifiers.
                let arg = match call.arg_types.first() {
                    None => None,
                    Some(_) if transition.arg == Some(Storage::Oid) => {
                        assert_eq!(
                            aggregated,
                            if transition.name.ends_with("larger") {
                                f::F_MAX_OID
                            } else {
                                f::F_MIN_OID
                            }
                        );
                        seen.push(transition.name);
                        continue;
                    }
                    Some(of) => {
                        let storage = s.type_info(*of).ok().map(|t| t.layout.storage);
                        let column = match storage.filter(|_| transition.arg.is_some()) {
                            Some(Storage::Int2) => G,
                            Some(Storage::Int4) => DAY,
                            Some(Storage::Int8) => N,
                            Some(Storage::Bool) => YES,
                            _ => NAME,
                        };
                        Some((column, *of))
                    }
                };
                seen.push(transition.name);
                let list = [G, N, NAME, DAY, YES];
                let position = |c: i16| list.iter().position(|l| *l == c).unwrap() as i16 + 1;
                let types = [call.result_type, state];
                let arg = arg
                    .map(|(column, _)| typed(OUTER, position(column), TYPES[column as usize - 1]));
                let mut one = aggregate(aggregated, 0, arg.clone(), types);
                one.aggargtypes = call.arg_types.iter().map(|t| Node::OidItem(*t)).collect();
                let mut part = one.clone();
                (part.aggno, part.aggtransno) = (1, 1);
                part.aggfilter = Some(typed(OUTER, position(YES), t::BOOLOID));
                let read = |qual| scan(1, qual, list.map(col).to_vec());
                let both_of = || vec![one.clone().into(), part.clone().into()];
                for qual in [vec![], vec![less(col(ID), int(0))]] {
                    // In one group, also when there are no rows.
                    let rows = both(
                        kit,
                        &[table],
                        &grouped(read(qual.clone()), &[], both_of(), vec![]),
                        true,
                    );
                    assert_eq!(rows.len(), 1);
                    let keys = [(1, 94), (3, 98)];
                    let mut list = both_of();
                    list.push(typed(OUTER, 3, t::TEXTOID));
                    list.push(typed(OUTER, 1, t::INT2OID));
                    both(kit, &[table], &grouped(read(qual), &keys, list, vec![]), false);
                }
                break;
            }
        }
    }
    for transition in TRANSITIONS {
        assert!(seen.contains(&transition.name), "{} has no aggregate", transition.name);
    }
}

#[test]
fn the_groups_that_meet_a_condition() {
    let kit = &mut kit();
    let table = table(kit, "t", ROWS);
    let count = || Node::from(aggregate(f::F_COUNT_, 0, None, [t::INT8OID, t::INT8OID]));
    let having = operator(413, f::F_INT8GT, vec![count(), constant(t::INT8OID, Datum::Int8(20))]);
    let read = scan(1, vec![], vec![col(K), col(DAY)]);
    let list = vec![typed(OUTER, 1, t::INT4OID), count()];
    let rows = both(kit, &[table], &grouped(read, &[(1, 96)], list, vec![having]), false);
    assert!(!rows.is_empty() && rows.len() < 900);
}

fn joined(kind: JoinType, joinqual: Vec<Node>, qual: Vec<Node>, wide: bool) -> Node {
    // The outer side gives id, k and name; the inner one id and k, or n when the key is of another type.
    let left = scan(1, vec![less(col(ID), int(3000))], vec![col(ID), col(K), col(NAME)]);
    let of = |c: i16| typed(2, c, TYPES[c as usize - 1]);
    let cast = |v| function(f::F_INT8_INT4, t::INT8OID, vec![v]);
    let (key, key_type) = if wide { (cast(of(ID)), t::INT8OID) } else { (of(ID), t::INT4OID) };
    let right = scan(2, vec![], vec![of(NAME), key]);
    let inner = |c, of| typed(INNER, c, of);
    let read = vec![typed(OUTER, 1, t::TEXTOID), typed(OUTER, 2, key_type)];
    let hash = Hash {
        plan: Plan { lefttree: Some(right), total_cost: 10.0, ..plan(read) },
        hashkeys: vec![typed(OUTER, 2, key_type)],
        ..Default::default()
    };
    let mut list = vec![typed(OUTER, 1, t::INT4OID), typed(OUTER, 3, t::TEXTOID)];
    if !matches!(kind, JoinType::JoinSemi | JoinType::JoinAnti) {
        list.extend([inner(1, t::TEXTOID), inner(2, key_type)]);
    }
    let (opno, function, hashes) =
        if wide { (15, f::F_INT48EQ, 15) } else { (96, f::F_INT4EQ, 96) };
    let key = typed(OUTER, 2, t::INT4OID);
    HashJoin {
        join: Join {
            plan: Plan { lefttree: Some(left), righttree: Some(hash.into()), qual, ..plan(list) },
            jointype: kind,
            joinqual,
            ..Default::default()
        },
        hashclauses: vec![operator(opno, function, vec![key.clone(), inner(2, key_type)])],
        hashoperators: vec![Node::OidItem(Oid(hashes))],
        hashcollations: vec![Node::OidItem(Oid::INVALID)],
        hashkeys: vec![key],
    }
    .into()
}

#[test]
fn the_joins_by_hash() {
    use JoinType::{JoinAnti, JoinFull, JoinInner, JoinLeft, JoinRight, JoinSemi};
    let kit = &mut kit();
    let tables = [table(kit, "a", 4000), table(kit, "b", 1500)];
    let names = |a: Node, b: Node| operator(664, f::F_TEXT_LT, vec![a, b]);
    let (outer, inner) = (|| typed(OUTER, 3, t::TEXTOID), || typed(INNER, 1, t::TEXTOID));
    for kind in [JoinInner, JoinLeft, JoinRight, JoinFull, JoinSemi, JoinAnti] {
        for wide in [false, true] {
            for more in [vec![], vec![names(outer(), inner())]] {
                let rows = both(kit, &tables, &joined(kind, more, vec![], wide), false);
                assert!(!rows.is_empty());
            }
        }
    }
    let qual =
        NullTest { arg: Some(inner()), nulltesttype: NullTestType::IsNull, ..Default::default() };
    both(kit, &tables, &joined(JoinLeft, vec![], vec![qual.into()], false), false);
    // The groups of a join.
    let count = aggregate(f::F_COUNT_, 0, None, [t::INT8OID, t::INT8OID]);
    let list = vec![typed(OUTER, 2, t::TEXTOID), count.into()];
    let tree = grouped(joined(JoinInner, vec![], vec![], false), &[(2, 98)], list, vec![]);
    both(kit, &tables, &tree, false);
}

fn sorted(child: Node, of: &[i16], by: &[(i16, u32, bool)]) -> Node {
    Sort {
        plan: Plan { lefttree: Some(child), ..plan(given(of)) },
        num_cols: by.len() as i32,
        sort_col_idx: by.iter().map(|b| b.0).collect(),
        sort_operators: by.iter().map(|b| Oid(b.1)).collect(),
        collations: vec![C; by.len()],
        nulls_first: by.iter().map(|b| b.2).collect(),
    }
    .into()
}

#[test]
fn rows_in_order_and_the_first_ones() {
    let kit = &mut kit();
    let table = table(kit, "t", ROWS);
    let read = [X, NAME, N, ID];
    let child = || scan(1, vec![], read.map(col).to_vec());
    // The last one tells the rows that are equal by the others apart.
    let orders: [&[(i16, u32, bool)]; 3] = [
        &[(1, 672, false), (2, 664, true), (4, 97, false)],
        &[(2, 666, true), (1, 674, false), (4, 521, false)],
        &[(3, 412, true), (4, 97, false)],
    ];
    for by in orders {
        let tree = sorted(child(), &read, by);
        let all = both(kit, &[table], &tree, true);
        assert_eq!(all.len(), ROWS as usize);
        for count in [0_i64, 10, 9000] {
            let limit = |child| -> Node {
                let limit_count = Some(constant(t::INT8OID, Datum::Int8(count)));
                let plan = Plan { lefttree: Some(child), ..plan(given(&read)) };
                Limit { plan, limit_count, ..Default::default() }.into()
            };
            let tree = limit(by_columns(tree.clone(), 100).unwrap());
            let some = answer(kit, statement(&[table], tree, 0)).unwrap();
            assert_eq!(some, all[..count as usize]);
        }
    }
}

#[test]
fn some_tables_one_after_another() {
    let kit = &mut kit();
    let tables = [table(kit, "a", 9000), table(kit, "b", 100)];
    let second = |c: i16| typed(2, c, TYPES[c as usize - 1]);
    let child = scan(2, vec![], vec![second(ID), second(NAME)]);
    let appendplans = vec![scan(1, vec![less(col(K), int(100))], vec![col(ID), col(NAME)]), child];
    let list = vec![typed(OUTER, 1, t::INT4OID), typed(OUTER, 2, t::TEXTOID)];
    let append =
        Append { plan: plan(list), appendplans, part_prune_index: -1, ..Default::default() };
    both(kit, &tables, &append.into(), true);
}

/// `100 / k`, which fails for some rows.
fn divided() -> Node {
    function(f::F_INT4DIV, t::INT4OID, vec![int(100), col(K)])
}

#[test]
fn a_value_that_fails_is_left_to_the_rows() {
    let kit = &mut kit();
    let table = table(kit, "t", ROWS);
    let zero = operator(518, f::F_INT4NE, vec![col(K), int(0)]);
    let positive = |a| operator(521, f::F_INT4GT, vec![a, int(10)]);
    // The rows never work it out when the first condition is false, and neither do the columns.
    let quals = vec![zero.clone(), positive(divided())];
    both(kit, &[table], &scan(1, quals, vec![col(ID)]), true);
    // In one condition the columns do, and the rows give the result.
    let and = BoolExpr {
        boolop: BoolExprType::AndExpr,
        args: vec![zero, positive(divided())],
        ..Default::default()
    };
    let tree = scan(1, vec![and.into()], vec![col(ID)]);
    let expected = answer(kit, statement(&[table], tree.clone(), 0)).unwrap();
    let columns = by_columns(tree, 100).unwrap();
    assert_eq!(answer(kit, statement(&[table], columns, 0)).unwrap(), expected);
    assert_eq!(std::mem::take(&mut kit.session.slot::<Failed>().0), 1);
    // After some rows were given.
    let rare = |a| operator(518, f::F_INT4NE, vec![a, int(ROWS - 5)]);
    let late = function(f::F_INT4MI, t::INT4OID, vec![col(ID), int(ROWS - 5)]);
    let late = function(f::F_INT4DIV, t::INT4OID, vec![int(9), late]);
    let or = BoolExpr {
        boolop: BoolExprType::AndExpr,
        args: vec![rare(col(ID)), positive(late.clone())],
        ..Default::default()
    };
    let not: Node =
        BoolExpr { boolop: BoolExprType::NotExpr, args: vec![or.into()], ..Default::default() }
            .into();
    let tree = scan(1, vec![not], vec![col(ID)]);
    let expected = answer(kit, statement(&[table], tree.clone(), 0)).unwrap();
    assert!(expected.len() > 8192);
    let columns = by_columns(tree, 100).unwrap();
    assert_eq!(answer(kit, statement(&[table], columns, 0)).unwrap(), expected);
    assert_eq!(std::mem::take(&mut kit.session.slot::<Failed>().0), 1);
    // The error is the one of the rows.
    let tree = scan(1, vec![], vec![divided()]);
    let columns = by_columns(tree, 100).unwrap();
    let error = answer(kit, statement(&[table], columns, 0)).unwrap_err();
    assert_eq!((error.code, &*error.message), (states::DIVISION_BY_ZERO, "division by zero"));
}

#[test]
fn what_is_left_to_the_rows() {
    let kit = &mut kit();
    let table = table(kit, "t", 10);
    let s = &mut kit.session;
    let mut takes = |node: &Node| vectorizes(s, node).unwrap();
    assert!(takes(&scan(1, vec![], vec![col(ID)])));
    // A function out of the list, and a text in an order that is not the one of the bytes.
    let upper = function(f::F_UPPER_TEXT, t::TEXTOID, vec![col(NAME)]);
    assert!(!takes(&scan(1, vec![], vec![upper.clone()])));
    let mut by = operator(664, f::F_TEXT_LT, vec![col(NAME), col(NAME)]);
    if let Node::OpExpr(n) = &mut by {
        // `unicode`
        n.inputcollid = Oid(963);
    }
    assert!(!takes(&scan(1, vec![by], vec![col(ID)])));
    // The groups of floats, whose zeros show how they were written.
    let read = |c| scan(1, vec![], vec![col(c)]);
    let one = |of: Oid| vec![typed(OUTER, 1, of)];
    assert!(!takes(&grouped(read(X), &[(1, 670)], one(t::FLOAT8OID), vec![])));
    assert!(takes(&grouped(read(N), &[(1, 410)], one(t::INT8OID), vec![])));
    // A sum of floats, which depends on the order.
    let sum = aggregate(f::F_SUM_FLOAT8, 0, one(t::FLOAT8OID).pop(), [t::FLOAT8OID; 2]);
    assert!(!takes(&grouped(read(X), &[], vec![sum.into()], vec![])));
    // A scan by rows can be under a part by columns, unless running it again would do something else.
    let count = || vec![aggregate(f::F_COUNT_, 0, None, [t::INT8OID; 2]).into()];
    assert!(takes(&grouped(scan(1, vec![], vec![upper]), &[], count(), vec![])));
    let random = function(f::F_RANDOM_, t::FLOAT8OID, vec![]);
    assert!(!takes(&grouped(scan(1, vec![], vec![random]), &[], count(), vec![])));
    let _ = table;
}

#[test]
fn what_each_node_did_and_what_went_to_disk() {
    let kit = &mut kit();
    let tables = [table(kit, "a", 4000), table(kit, "b", 1500)];
    let count = aggregate(f::F_COUNT_, 0, None, [t::INT8OID, t::INT8OID]);
    let having =
        operator(413, f::F_INT8GT, vec![count.clone().into(), constant(t::INT8OID, 1000_i64)]);
    let list = vec![typed(OUTER, 2, t::TEXTOID), count.into()];
    let join = joined(JoinType::JoinLeft, vec![], vec![], false);
    let tree = grouped(join, &[(2, 98)], list, vec![having]);
    let by_rows = measured(kit, statement(&tables, tree.clone(), 0), COUNTS);
    let tree = by_columns(tree, 0).unwrap();
    let report = measured(kit, statement(&tables, tree, 0), COUNTS);
    // The groups, the join, its two scans and the table; the node over them is the first one.
    for id in 0..5 {
        let (rows, columns) = (&by_rows.nodes[&id], &report.nodes[&(id + 1)]);
        assert_eq!(counts(columns), counts(rows), "{id}");
        assert_eq!(columns.facts.filtered, rows.facts.filtered, "{id}");
    }
    assert_eq!(counts(&report.nodes[&0]), counts(&by_rows.nodes[&0]));
    let tables = report.nodes.values().filter_map(|node| match &node.facts.detail {
        Detail::Hash(table) => Some((table.first_batches, table.batches, table.peak > 0)),
        _ => None,
    });
    assert_eq!(tables.collect::<Vec<_>>(), [(1, 1, true)]);

    let tables = [table(kit, "many", ROWS)];
    let read = [NAME, ID];
    let child = scan(1, vec![], read.map(col).to_vec());
    let tree = sorted(child, &read, &[(1, 664, false), (2, 97, false)]);
    let before = kit.temp_bytes();
    let columns = by_columns(tree, 100).unwrap();
    let sort = |kit: &mut Kit| {
        let report = measured(kit, statement(&tables, columns.clone(), 0), COUNTS);
        let of = |node: &NodeReport| match &node.facts.detail {
            Detail::Sort(sort) => Some((sort.method, sort.space.on_disk, sort.space.bytes > 0)),
            _ => None,
        };
        let sorts: Vec<_> = report.nodes.values().filter_map(of).collect();
        (sorts, kit.temp_bytes() - before)
    };
    assert_eq!(sort(kit), (vec![(SortMethod::Quick, false, true)], 0));
    kit.session.guc.set("work_mem", "64");
    let (sorts, written) = sort(kit);
    assert_eq!(sorts, [(SortMethod::ExternalMerge, true, true)]);
    assert!(written > 0);
}

#[test]
fn a_part_that_runs_again_with_another_value() {
    let kit = &mut kit();
    let tables = [table(kit, "a", 30), table(kit, "b", 500)];
    let count = aggregate(f::F_COUNT_, 0, None, [t::INT8OID, t::INT8OID]);
    let of = typed(2, ID, t::INT4OID);
    let params: Bitmapset = [0].into_iter().collect();
    let mut child = scan(2, vec![less(of, param(0, t::INT4OID))], vec![]);
    let node = |node: &mut Node| {
        let plan = node.plan_mut().unwrap();
        (plan.all_param, plan.ext_param) = (params.clone(), params.clone());
    };
    node(&mut child);
    let mut inner = grouped(child, &[], vec![count.into()], vec![]);
    node(&mut inner);
    let mut tree = |inner: Node, store: bool| {
        kit.session.slot::<ByColumns>().0 = store;
        let paramval = Some(Box::new(Var {
            varno: OUTER,
            varattno: 1,
            vartype: t::INT4OID,
            ..Default::default()
        }));
        let list = vec![typed(OUTER, 1, t::INT4OID), typed(INNER, 1, t::INT8OID)];
        let outer = scan(1, vec![], vec![col(ID)]);
        let plan = Plan { lefttree: Some(outer), righttree: Some(inner), ..plan(list) };
        let join = Join { plan, ..Default::default() };
        let tree =
            NestLoop { join, nest_params: vec![NestLoopParam { paramno: 0, paramval }.into()] };
        let stmt = statement(&tables, tree.into(), 1);
        (answer(kit, stmt.clone()).unwrap(), measured(kit, stmt, COUNTS))
    };
    let (expected, by_rows) = tree(inner.clone(), false);
    assert_eq!(expected[29], "Some(29),Some(29i8)");
    for store in [false, true] {
        let (answer, report) = tree(by_columns(inner.clone(), 100).unwrap(), store);
        assert_eq!(answer, expected);
        // The groups and the table count all the turns; the node over them comes before.
        for id in [2, 3] {
            let (rows, columns) = (&by_rows.nodes[&id], &report.nodes[&(id + 1)]);
            assert_eq!(counts(rows).1, 30);
            assert_eq!(counts(columns), counts(rows), "{id} {store}");
            assert_eq!(columns.facts.filtered, rows.facts.filtered, "{id} {store}");
        }
    }
}

#[test]
fn a_value_that_does_not_fit_in_a_column_of_the_groups() {
    let kit = &mut kit();
    let table = table(kit, "t", 10);
    let mut row = vec![Some(1.into()), None, None, None, None, None, None, None];
    row[NAME as usize - 1] = Some(Datum::text("x".repeat(200_000)));
    kit.rows(table, vec![row]);
    let count = aggregate(f::F_COUNT_, 0, None, [t::INT8OID, t::INT8OID]);
    let read = scan(1, vec![], vec![col(NAME)]);
    let tree = grouped(read, &[(1, 98)], vec![typed(OUTER, 1, t::TEXTOID), count.into()], vec![]);
    let sorted = |mut rows: Vec<String>| {
        rows.sort();
        rows
    };
    let expected = sorted(answer(kit, statement(&[table], tree.clone(), 0)).unwrap());
    let columns = by_columns(tree, 100).unwrap();
    assert_eq!(sorted(answer(kit, statement(&[table], columns, 0)).unwrap()), expected);
    assert_eq!(kit.session.slot::<Failed>().0, 1);
}
