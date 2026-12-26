//! Plans that read tables and other plans, made by hand.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_am, pg_class, pg_index, pg_type as t};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::sites::{RowSite, Site};
use teseladb_rel_core::{Datum, Oid, Row, SqlResult, functions as f, states};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    BitmapAnd, BitmapHeapScan, BitmapIndexScan, BitmapOr, BoolExpr, BoolExprType, CompareType,
    Const, CteScan, INDEX_VAR, IndexOnlyScan, IndexScan, Limit, NamedTuplestoreScan, Node,
    NullTest, NullTestType, OUTER_VAR, Plan, PlannedStmt, RangeTblEntry, RecursiveUnion,
    RelabelType, RowCompareExpr, SampleScan, ScalarArrayOpExpr, Scan, ScanDirection, SeqScan,
    SubqueryScan, TableSampleClause, TidRangeScan, TidScan, ValuesScan, Var, WorkTableScan,
};
use teseladb_rel_testkit::{Kit, Unserving, vector};

use super::sort_tests::sort;
use super::tests::{
    EQ, FUNCTIONS, GT, LT, PLUS, boolean, fetches, int, op, param, plan, result, rows, select,
    sublink, targets, var,
};
use crate::instrument::tests::{COUNTS, counts, measured};
use crate::sites::{Placed, asking};

type Rows = Vec<Vec<Option<i32>>>;

/// A table `t (a, b)` with ten rows, `a` from 1 to 10 and `b` the remainder by 3, and an index by both columns.
fn table() -> (Kit, Oid, Oid) {
    let mut kit = Kit::new(FUNCTIONS);
    let table = kit.table("t", &[("a", t::INT4OID), ("b", t::INT4OID)], &[]);
    kit.rows(table, (1..=10).map(|a| vec![Some(a.into()), Some((a % 3).into())]).collect());
    let index = kit.index(table, "t_a_b", &[1, 2], false);
    classes(&mut kit, index, &[Oid(1978), Oid(1978)]);
    (kit, table, index)
}

/// Says the classes of the columns of an index, which the double leaves out.
pub(super) fn classes(kit: &mut Kit, index: Oid, classes: &[Oid]) {
    let catalog = kit.session.catalog();
    let s = &mut kit.session;
    let found =
        catalog.scan(s, pg_index::INDEX_RELATION_ID, &[(pg_index::INDEXRELID, index.into())]);
    let classes = vector(t::OIDOID, classes);
    let row = found.unwrap()[0].with(pg_index::INDCLASS, Some(classes));
    catalog.update(s, pg_index::INDEX_RELATION_ID, row).unwrap();
}

fn scan(list: Vec<Node>, qual: Vec<Node>) -> Scan {
    Scan { plan: Plan { qual, ..plan(list) }, scanrelid: 1 }
}

pub(super) fn over(table: Oid, tree: impl Into<Node>, params: usize) -> PlannedStmt {
    let entry = RangeTblEntry { relid: table, ..RangeTblEntry::default() };
    PlannedStmt { rtable: vec![entry.into()], ..select(tree, vec![], params) }
}

fn column(rows: SqlResult<Rows>) -> Vec<i32> {
    rows.unwrap().into_iter().map(|row| row[0].unwrap()).collect()
}

pub(super) fn key(attnum: i16) -> Node {
    var(INDEX_VAR, attnum)
}

fn ctid() -> Node {
    let (varno, varattno, vartype, vartypmod) = (1, -1, t::TIDOID, -1);
    Var { varno, varattno, vartype, vartypmod, ..Var::default() }.into()
}

fn place(block: u32, item: u16) -> Node {
    let constvalue = Some(crate::expr::tid((block, item)));
    teseladb_rel_nodes::Const { consttype: t::TIDOID, constvalue, ..Default::default() }.into()
}

#[test]
fn all_the_rows_of_a_table() {
    let (mut kit, table, _) = table();
    let qual = vec![op(EQ, var(1, 2), int(1))];
    let tree = SeqScan { scan: scan(vec![op(PLUS, var(1, 1), int(100))], qual) };
    let stmt = over(table, tree, 0);
    assert_eq!(column(rows(&mut kit, stmt.clone())), [101, 104, 107, 110]);
    let steps = [(2, true), (1, false), (0, true), (2, false)];
    let all = fetches(&mut kit, stmt, &steps).unwrap();
    let some = |list: &[i32]| list.iter().map(|n| Some(*n)).collect::<Vec<_>>();
    assert_eq!(all, [some(&[101, 104]), some(&[101]), some(&[104, 107, 110]), some(&[110, 107])]);
}

#[test]
fn a_plan_tells_where_its_rows_are_while_they_are_those_of_the_table() {
    let (mut kit, table, _) = table();
    let mut sites = |tree: Node| {
        let stmt = Rc::new(over(table, tree, 0));
        let (s, mut dest) = (&mut kit.session, Placed::default());
        let mut running = crate::execute(s, stmt, Rc::new([])).unwrap();
        asking(s, |s| running.run(s, true, 2, &mut dest)).unwrap();
        assert_eq!(dest.rows.rows.len(), 2);
        dest.sites
    };
    let read = |list: Vec<Node>| Node::from(SeqScan { scan: scan(list, vec![]) });
    let whole = || read(vec![var(1, 1), var(1, 2)]);
    let found = sites(whole());
    let place = |site: RowSite| match site {
        RowSite::Stored(Site { ctid, table: of, .. }) if of == table => ctid.1,
        other => panic!("{other:?}"),
    };
    assert_eq!(place(found[1]), place(found[0]) + 1);
    let limit = Limit {
        plan: Plan { lefttree: Some(whole()), ..plan(vec![var(OUTER_VAR, 1)]) },
        ..Limit::default()
    };
    assert_eq!(sites(limit.into()), found);
    // Another list of columns and another order make other rows.
    assert_eq!(sites(read(vec![var(1, 1)])), [RowSite::Formed; 2]);
    assert_eq!(sites(sort(whole(), &[(1, LT)]).into()), [RowSite::Formed; 2]);
}

#[test]
fn a_sample_needs_its_arguments() {
    let (mut kit, table, _) = table();
    let real = |value: Option<f32>| -> Node {
        let constvalue = value.map(Datum::Float4);
        teseladb_rel_nodes::Const { consttype: t::FLOAT4OID, constvalue, ..Default::default() }
            .into()
    };
    let mut run = |arg, repeatable: Option<Node>| {
        let clause = TableSampleClause { args: vec![arg], repeatable, ..Default::default() };
        let scan = scan(vec![var(1, 1)], vec![]);
        rows(&mut kit, over(table, SampleScan { scan, tablesample: Some(Box::new(clause)) }, 0))
    };
    assert_eq!(run(real(Some(100.0)), None).unwrap().len(), 10);
    assert_eq!(run(real(Some(0.0)), None).unwrap().len(), 0);
    let error = run(real(None), None).unwrap_err();
    assert_eq!(error.message, "TABLESAMPLE parameter cannot be null");
    let error = run(real(Some(1.0)), Some(real(None))).unwrap_err();
    assert_eq!(error.message, "TABLESAMPLE REPEATABLE parameter cannot be null");
}

#[test]
fn the_rows_at_some_places() {
    let (mut kit, table, _) = table();
    let all = kit.session.relation(table).unwrap();
    let store = kit.session.store();
    let mut read = store.scan(&mut kit.session, &all, Default::default()).unwrap();
    let mut places = Vec::new();
    while let Some(row) = read.next(&mut kit.session, Default::default()).unwrap() {
        places.push(row.ctid);
    }
    let at = |i: usize| place(places[i].0, places[i].1);
    let equal = |other| op(EQ, ctid(), other);
    // The places come in their order, once each one.
    let tidquals = vec![equal(at(7)), equal(at(2)), equal(at(7)), equal(place(900, 1))];
    let tree = TidScan { scan: scan(vec![var(1, 1)], vec![]), tidquals };
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [3, 8]);
    let tidrangequals = vec![op(2800, ctid(), at(2)), op(2802, at(5), ctid())];
    let tree = TidRangeScan { scan: scan(vec![var(1, 1)], vec![]), tidrangequals };
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [4, 5, 6]);
}

fn by_index(kit: &mut Kit, (table, index): (Oid, Oid), quals: Vec<Node>) -> Vec<i32> {
    let indexorderdir = ScanDirection::ForwardScanDirection;
    let scan = scan(vec![var(1, 1)], vec![]);
    let tree =
        IndexScan { scan, indexid: index, indexqual: quals, indexorderdir, ..Default::default() };
    column(rows(kit, over(table, tree, 0)))
}

#[test]
fn an_index_answers_its_conditions() {
    let (mut kit, table, index) = table();
    let mut run = |quals| by_index(&mut kit, (table, index), quals);
    assert_eq!(run(vec![op(GT, key(1), int(8))]), [9, 10]);
    assert_eq!(run(vec![op(GT, key(1), op(PLUS, int(4), int(4)))]), [9, 10]);
    assert_eq!(run(vec![op(LT, key(1), int(5)), op(EQ, key(2), int(1))]), [1, 4]);
    assert_eq!(run(vec![op(LT, key(1), int(None))]), []);
    let test = |nulltesttype| NullTest { arg: Some(key(1)), nulltesttype, ..Default::default() };
    assert_eq!(run(vec![test(NullTestType::IsNull).into()]), []);
    assert_eq!(run(vec![test(NullTestType::IsNotNull).into()]).len(), 10);
}

#[test]
fn an_index_of_identifiers_takes_an_integer() {
    let mut kit = Kit::new(FUNCTIONS);
    let table = kit.table("o", &[("a", t::OIDOID), ("b", t::INT4OID)], &[]);
    let row = |n: i32| vec![Some(Datum::Oid(Oid(n.cast_unsigned()))), Some(n.into())];
    kit.rows(table, (1..=5).map(row).collect());
    let index = kit.index(table, "o_a", &[1], false);
    classes(&mut kit, index, &[Oid(1981)]);
    let label = |arg| RelabelType { arg: Some(arg), resulttype: t::OIDOID, ..Default::default() };
    let scan = |right: Node| {
        let indexqual = vec![op(607, key(1), label(right).into())];
        let indexorderdir = ScanDirection::ForwardScanDirection;
        let scan = scan(vec![var(1, 2)], vec![]);
        over(
            table,
            IndexScan { scan, indexid: index, indexqual, indexorderdir, ..Default::default() },
            0,
        )
    };
    assert_eq!(column(rows(&mut kit, scan(int(4)))), [4]);
    assert_eq!(column(rows(&mut kit, scan(op(PLUS, int(1), int(2))))), [3]);
}

#[test]
fn an_index_looks_for_the_elements_of_an_array() {
    let (mut kit, table, index) = table();
    let mut run = |values: Vec<Option<i32>>| {
        let layout = kit.session.type_info(t::INT4OID).unwrap().layout;
        let values = values.into_iter().map(|v| v.map(Datum::from)).collect();
        let array = teseladb_rel_core::array::Array::vector(t::INT4OID, values);
        let constvalue = Some(array.to_datum(layout).unwrap());
        let array = teseladb_rel_nodes::Const {
            consttype: t::INT4ARRAYOID,
            constvalue,
            ..Default::default()
        };
        let any = ScalarArrayOpExpr {
            opno: Oid(EQ),
            opfuncid: f::F_INT4EQ,
            use_or: true,
            args: vec![key(1), array.into()],
            ..Default::default()
        };
        by_index(&mut kit, (table, index), vec![any.into()])
    };
    assert_eq!(run(vec![Some(4), None, Some(2), Some(40)]), [2, 4]);
    assert_eq!(run(vec![None]), []);
    assert_eq!(run(vec![]), []);
}

/// `(a, b) < (3, 2)`.
fn less_than_a_row(first: Node, second: Node) -> Node {
    let oids = |list: [u32; 2]| list.map(|o| Node::OidItem(Oid(o))).to_vec();
    RowCompareExpr {
        cmptype: CompareType::CompareLt,
        opnos: oids([LT, LT]),
        opfamilies: oids([1976, 1976]),
        inputcollids: oids([0, 0]),
        largs: vec![first, second],
        rargs: vec![int(3), int(2)],
    }
    .into()
}

#[test]
fn a_comparison_of_rows_is_tested_again() {
    let (mut kit, table, index) = table();
    kit.rows(table, vec![vec![Some(3.into()), Some(1.into())]]);
    let tree = IndexScan {
        scan: scan(vec![var(1, 1), var(1, 2)], vec![]),
        indexid: index,
        indexqual: vec![less_than_a_row(key(1), key(2))],
        indexqualorig: vec![less_than_a_row(var(1, 1), var(1, 2))],
        indexorderdir: ScanDirection::BackwardScanDirection,
        ..Default::default()
    };
    // The row (3, 0) of the table meets it too.
    let pairs = [(3, 1), (3, 0), (2, 2), (1, 1)];
    let wanted: Rows = pairs.iter().map(|(a, b)| vec![Some(*a), Some(*b)]).collect();
    assert_eq!(rows(&mut kit, over(table, tree, 0)), Ok(wanted.clone()));
    let tree = IndexOnlyScan {
        scan: scan(vec![key(1), key(2)], vec![]),
        indexid: index,
        indexqual: vec![less_than_a_row(key(1), key(2))],
        recheckqual: vec![less_than_a_row(key(1), key(2))],
        indextlist: targets(vec![var(1, 1), var(1, 2)]),
        indexorderdir: ScanDirection::BackwardScanDirection,
        ..Default::default()
    };
    assert_eq!(rows(&mut kit, over(table, tree, 0)), Ok(wanted));
}

#[test]
fn the_rows_several_indexes_find() {
    let (mut kit, table, index) = table();
    let find = |qual: Node| -> Node {
        let scan = scan(vec![], vec![]);
        BitmapIndexScan { scan, indexid: index, indexqual: vec![qual], ..Default::default() }.into()
    };
    let run = |kit: &mut Kit, source: Node, original: Node| {
        let mut scan = scan(vec![var(1, 1)], vec![]);
        scan.plan.lefttree = Some(source);
        let tree = BitmapHeapScan { scan, bitmapqualorig: vec![original] };
        column(rows(kit, over(table, tree, 0)))
    };
    let (low, high) = (|| find(op(LT, key(1), int(4))), || find(op(GT, key(1), int(8))));
    let one = || find(op(EQ, key(2), int(1)));
    let or = || BitmapOr { bitmapplans: vec![low(), high()], ..Default::default() };
    assert_eq!(run(&mut kit, or().into(), boolean(true)), [1, 2, 3, 9, 10]);
    let and = BitmapAnd { bitmapplans: vec![or().into(), one()], ..Default::default() };
    assert_eq!(run(&mut kit, and.into(), boolean(true)), [1, 10]);
    // The entries of two indexes are of the same rows, though not of the same writes.
    let other = kit.index(table, "t_b", &[2], false);
    classes(&mut kit, other, &[Oid(1978)]);
    let one = || {
        let (scan, indexqual) = (scan(vec![], vec![]), vec![op(EQ, key(1), int(1))]);
        Node::from(BitmapIndexScan { scan, indexid: other, indexqual, ..Default::default() })
    };
    let and = BitmapAnd { bitmapplans: vec![low(), one()], ..Default::default() };
    assert_eq!(run(&mut kit, and.into(), boolean(true)), [1]);
    let or = BitmapOr { bitmapplans: vec![low(), one()], ..Default::default() };
    assert_eq!(run(&mut kit, or.into(), boolean(true)), [1, 2, 3, 4, 7, 10]);
    // With no memory for the places it reads all the table and tests the condition again.
    kit.rows(table, (11..=3000).map(|a| vec![Some(a.into()), Some((a % 3).into())]).collect());
    kit.session.guc.set("work_mem", "64");
    let all = run(&mut kit, find(op(GT, key(1), int(8))), op(GT, var(1, 1), int(8)));
    assert_eq!((all.len(), all[0], all[2991]), (2992, 9, 3000));
}

fn values(lists: &[&[Node]]) -> ValuesScan {
    let width = lists[0].len() as i16;
    let scan = scan((1..=width).map(|i| var(1, i)).collect(), vec![]);
    ValuesScan { scan, values_lists: lists.iter().map(|l| Node::List(l.to_vec())).collect() }
}

#[test]
fn the_rows_of_values_and_of_a_subquery() {
    let mut kit = Kit::new(FUNCTIONS);
    let lists =
        values(&[&[int(1), int(None)], &[op(PLUS, int(1), int(1)), int(5)], &[int(3), int(6)]]);
    let all = rows(&mut kit, select(lists.clone(), vec![], 0));
    let wanted = vec![vec![Some(1), None], vec![Some(2), Some(5)], vec![Some(3), Some(6)]];
    assert_eq!(all, Ok(wanted));
    let qual = vec![op(GT, var(1, 1), int(1))];
    let scan = scan(vec![op(PLUS, var(1, 2), var(1, 1))], qual);
    let tree = SubqueryScan { scan, subplan: Some(lists.into()), ..Default::default() };
    assert_eq!(column(rows(&mut kit, select(tree, vec![], 0))), [7, 9]);
}

#[test]
fn a_whole_row_leaves_out_the_columns_of_the_executor() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut whole = |lists: ValuesScan, by_with: bool| {
        let row = Var { varno: 1, vartype: t::RECORDOID, vartypmod: -1, ..Var::default() };
        let scan = scan(vec![row.into()], vec![]);
        let stmt = if by_with {
            select(CteScan { scan, cte_plan_id: 1, cte_param: 0 }, vec![lists.into()], 1)
        } else {
            select(
                SubqueryScan { scan, subplan: Some(lists.into()), ..Default::default() },
                vec![],
                0,
            )
        };
        let s = &mut kit.session;
        let mut running = crate::execute(s, Rc::new(stmt), Rc::new([])).unwrap();
        let mut dest = Collect::default();
        running.run(s, true, 0, &mut dest).unwrap();
        dest.rows
    };
    for by_with in [false, true] {
        let alone = whole(values(&[&[int(1)], &[int(2)]]), by_with);
        let mut lists = values(&[&[int(1), int(7)], &[int(2), int(8)]]);
        assert_ne!(whole(lists.clone(), by_with), alone);
        let Node::TargetEntry(entry) = &mut lists.scan.plan.targetlist[1] else { unreachable!() };
        entry.resjunk = true;
        assert_eq!(whole(lists, by_with), alone);
    }
}

#[test]
fn two_readers_of_a_query_of_with() {
    let mut kit = Kit::new(FUNCTIONS);
    let read = |qual| {
        let scan = scan(vec![var(1, 1)], qual);
        CteScan { scan, cte_plan_id: 1, cte_param: 0 }
    };
    // Each row of the outer reader looks for the first one of the inner reader that is greater.
    let mut inner = read(vec![op(GT, var(1, 1), param(1, t::INT4OID))]);
    inner.scan.plan.all_param = [0, 1].into_iter().collect();
    let link = teseladb_rel_nodes::SubPlan {
        plan_id: 2,
        par_param: vec![Node::IntItem(1)],
        args: vec![var(1, 1)],
        ..sublink(teseladb_rel_nodes::SubLinkType::ExistsSublink)
    };
    let mut outer = read(vec![]);
    outer.scan.plan.targetlist = targets(vec![var(1, 1), link.into()]);
    let cte = values(&[&[int(1)], &[int(2)], &[int(3)]]);
    let all = rows(&mut kit, select(outer, vec![cte.into(), inner.into()], 2));
    assert_eq!(
        all,
        Ok(vec![vec![Some(1), Some(1)], vec![Some(2), Some(1)], vec![Some(3), Some(0)]])
    );
}

/// `WITH RECURSIVE x(n) AS (VALUES (1) UNION [ALL] SELECT <next> FROM x WHERE <qual>)`.
fn recursive(kit: &mut Kit, next: Node, qual: Vec<Node>, distinct: bool) -> Vec<i32> {
    let work = WorkTableScan { scan: scan(vec![next], qual), wt_param: 0 };
    let mut work: Node = work.into();
    if let Node::WorkTableScan(n) = &mut work {
        n.scan.plan.all_param = [0].into_iter().collect();
    }
    let mut plan = plan(vec![var(1, 1)]);
    (plan.lefttree, plan.righttree) = (Some(values(&[&[int(1)]]).into()), Some(work));
    let mut tree = RecursiveUnion { plan, wt_param: 0, ..Default::default() };
    if distinct {
        tree.num_cols = 1;
        (tree.dup_col_idx, tree.dup_operators) = (vec![1], vec![Oid(EQ)]);
        tree.dup_collations = vec![Oid::INVALID];
    }
    column(rows(kit, select(tree, vec![], 1)))
}

#[test]
fn a_recursive_query_ends_when_a_step_gives_nothing() {
    let mut kit = Kit::new(FUNCTIONS);
    let next = || op(PLUS, var(1, 1), int(1));
    let all = recursive(&mut kit, next(), vec![op(LT, var(1, 1), int(5))], false);
    assert_eq!(all, [1, 2, 3, 4, 5]);
    // Without a condition it ends because the row was given already.
    assert_eq!(recursive(&mut kit, var(1, 1), vec![], true), [1]);
}

/// `with recursive x(n) as (values (1) union all (with y as materialized (select n from x) select n + 1 from y where n < 5))`
#[test]
fn a_query_of_with_inside_the_recursive_part() {
    let mut kit = Kit::new(FUNCTIONS);
    let all_param = || [0].into_iter().collect();
    let mut work = WorkTableScan { scan: scan(vec![var(1, 1)], vec![]), wt_param: 0 };
    work.scan.plan.all_param = all_param();
    let scan = scan(vec![op(PLUS, var(1, 1), int(1))], vec![op(LT, var(1, 1), int(5))]);
    let mut inner = CteScan { scan, cte_plan_id: 1, cte_param: 1 };
    inner.scan.plan.all_param = all_param();
    let mut plan = plan(vec![var(1, 1)]);
    (plan.lefttree, plan.righttree) = (Some(values(&[&[int(1)]]).into()), Some(inner.into()));
    let tree = RecursiveUnion { plan, wt_param: 0, ..Default::default() };
    let all = rows(&mut kit, select(tree, vec![work.into()], 2));
    assert_eq!(column(all), [1, 2, 3, 4, 5]);
}

#[test]
fn the_rows_a_trigger_reads_by_name() {
    use teseladb_rel_core::trigger::{TransitionTable, TransitionTables};
    let (mut kit, relation, _) = table();
    let given = std::rc::Rc::new(vec![Row(vec![Some(7.into()), None])]);
    let table = TransitionTable { name: "new_rows".into(), relation, rows: given };
    kit.session.slot::<TransitionTables>().0.push(table);
    let mut run = |name: &str| {
        let scan = scan(vec![var(1, 1), var(1, 2)], vec![]);
        let tree = NamedTuplestoreScan { scan, enrname: Some(name.into()) };
        rows(&mut kit, select(tree, vec![], 0))
    };
    assert_eq!(run("new_rows"), Ok(vec![vec![Some(7), None]]));
    let error = run("old_rows").unwrap_err();
    assert_eq!(error.message, "executor could not find named tuplestore \"old_rows\"");
}

#[test]
fn a_condition_that_is_false_leaves_the_row_out() {
    let (mut kit, table, _) = table();
    let not = BoolExpr {
        boolop: BoolExprType::NotExpr,
        args: vec![op(LT, var(1, 1), int(10))],
        ..Default::default()
    };
    let tree = SeqScan { scan: scan(vec![var(1, 1)], vec![not.into()]) };
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [10]);
    let nothing = result(vec![int(1)], Some(boolean(false)));
    assert_eq!(rows(&mut kit, select(nothing, vec![], 0)), Ok(vec![]));
}

#[test]
fn what_the_searches_of_an_index_did() {
    let (mut kit, table, index) = table();
    let find = |quals: Vec<Node>| -> Node {
        let scan = scan(vec![], vec![]);
        BitmapIndexScan { scan, indexid: index, indexqual: quals, ..Default::default() }.into()
    };
    let one = |n| find(vec![op(EQ, key(1), int(n))]);
    let both = find(vec![op(GT, key(1), int(8)), op(EQ, key(2), int(0))]);
    let or = BitmapOr { bitmapplans: vec![one(3), one(5), both], ..Default::default() };
    let mut heap = scan(vec![var(1, 1)], vec![]);
    heap.plan.lefttree = Some(or.into());
    let tree = BitmapHeapScan { scan: heap, bitmapqualorig: vec![boolean(true)] };
    let report = measured(&mut kit, over(table, tree, 0), COUNTS);
    let rows: Vec<_> = (0..5).map(|id| counts(&report.nodes[&id])).collect();
    assert_eq!(rows, [(3, 1), (0, 1), (1, 1), (1, 1), (1, 1)]);
    assert_eq!(report.nodes[&0].facts.detail, Detail::Blocks(1, 0));
    let searches: Vec<_> = (0..5).map(|id| report.nodes[&id].facts.searches).collect();
    assert_eq!(searches, [0, 0, 1, 1, 1]);

    let tree = IndexScan {
        scan: scan(vec![var(1, 1)], vec![]),
        indexid: index,
        indexqual: vec![op(EQ, key(1), int(4))],
        indexqualorig: vec![op(EQ, var(1, 1), int(4))],
        indexorderdir: ScanDirection::ForwardScanDirection,
        ..Default::default()
    };
    let report = measured(&mut kit, over(table, tree, 0), COUNTS);
    assert_eq!((counts(&report.nodes[&0]), report.nodes[&0].facts.searches), ((1, 1), 1));
}

/// Only a tree of ordered keys takes a list of values at once.
#[test]
fn an_index_that_takes_no_lists_is_searched_for_each_value() {
    let (mut kit, table, index) = table();
    let list = |values: &[Option<i32>]| {
        let values = values.iter().map(|v| v.map(Datum::from)).collect();
        let layout = ElementLayout::builtin(t::INT4OID).unwrap();
        let constvalue = Some(Array::vector(t::INT4OID, values).to_datum(layout).unwrap());
        Node::from(Const { consttype: t::INT4ARRAYOID, constvalue, ..Default::default() })
    };
    let any = |column, values: &[Option<i32>]| -> Node {
        ScalarArrayOpExpr {
            opno: Oid(EQ),
            opfuncid: f::F_INT4EQ,
            use_or: true,
            args: vec![key(column), list(values)],
            ..Default::default()
        }
        .into()
    };
    let mut run = |method: Oid, quals: Vec<Node>| {
        let catalog = kit.session.catalog();
        let key = [(pg_class::OID, index.into())];
        let found = catalog.scan(&mut kit.session, pg_class::RELATION_RELATION_ID, &key).unwrap();
        let row = found[0].with(pg_class::RELAM, Some(method.into()));
        catalog.update(&mut kit.session, pg_class::RELATION_RELATION_ID, row).unwrap();
        let below = BitmapIndexScan {
            scan: scan(vec![], vec![]),
            indexid: index,
            indexqual: quals,
            ..Default::default()
        };
        let mut heap = scan(vec![var(1, 1)], vec![]);
        heap.plan.lefttree = Some(below.into());
        let tree = BitmapHeapScan { scan: heap, bitmapqualorig: vec![boolean(true)] };
        let report = measured(&mut kit, over(table, tree.clone(), 0), COUNTS);
        let found = column(rows(&mut kit, over(table, tree, 0)));
        (found, report.nodes[&1].facts.searches, counts(&report.nodes[&1]).0)
    };
    let (tree, other) = (pg_am::BTREE_AM_OID, pg_am::GIST_AM_OID);
    // A value that is twice finds its rows twice, which are still one each.
    let twice = [Some(4), None, Some(2), Some(4), Some(40)];
    assert_eq!(run(tree, vec![any(1, &twice)]), (vec![2, 4], 1, 2));
    assert_eq!(run(other, vec![any(1, &twice)]), (vec![2, 4], 4, 3));
    let both = vec![any(1, &[Some(1), Some(2), Some(3)]), any(2, &[Some(1), Some(2)])];
    assert_eq!(run(other, both), (vec![1, 2], 6, 2));
    assert_eq!(run(other, vec![any(1, &[None])]), (vec![], 0, 0));
    assert_eq!(run(other, vec![any(1, &[])]), (vec![], 0, 0));
}

/// One that was filled after the snapshot was taken lacks rows for it: that is never an answer with fewer rows.
#[test]
fn an_index_that_lacks_rows_of_the_snapshot_is_not_read() {
    let (mut kit, table, index) = table();
    let quals = || vec![op(EQ, key(1), int(4))];
    let one = || scan(vec![var(1, 1)], vec![]);
    let whole = IndexScan {
        scan: one(),
        indexid: index,
        indexqual: quals(),
        indexorderdir: ScanDirection::ForwardScanDirection,
        ..Default::default()
    };
    let below = BitmapIndexScan {
        scan: scan(vec![], vec![]),
        indexid: index,
        indexqual: quals(),
        ..Default::default()
    };
    let mut heap = one();
    heap.plan.lefttree = Some(below.into());
    let bitmap = BitmapHeapScan { scan: heap, bitmapqualorig: vec![boolean(true)] };
    let plans = [over(table, whole, 0), over(table, bitmap, 0)];
    for plan in &plans {
        assert_eq!(column(rows(&mut kit, plan.clone())), [4]);
    }
    kit.session.slot::<Unserving>().0.insert(index);
    for plan in plans {
        let error = rows(&mut kit, plan).unwrap_err();
        assert_eq!(error.message, "index \"t_a_b\" is newer than the snapshot that reads by it");
        assert_eq!(error.code, states::INTERNAL_ERROR);
    }
}
