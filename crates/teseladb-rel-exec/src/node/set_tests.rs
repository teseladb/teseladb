//! Functions that return rows, limits and plans one after another, made by hand. The expected rows of `LIMIT`, of the
//! functions and of `JSON_TABLE` are those the reference gave for the same statements.

use std::rc::Rc;

use crate::expr::{Context, Env, Projection};
use crate::instrument::tests::shown;
use crate::state::{EState, Slot};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, PgFn, Row, functions as f, states};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::partition::PARTITION_STRATEGY_LIST;
use teseladb_rel_nodes::{
    Append, Const, FuncExpr, FunctionScan, JsonExpr, JsonTablePath, JsonTablePathScan, Limit,
    LimitOption, MergeAppend, Node, PartitionBoundSpec, PartitionPruneInfo, PartitionPruneStep,
    PartitionPruneStepOp, PartitionedRelPruneInfo, Plan, PlannedStmt, ProjectSet, RangeTblEntry,
    RangeTblFunction, Scan, SeqScan, TableFunc, TableFuncScan, TableFuncType, ValuesScan,
};
use teseladb_rel_testkit::Kit;

use super::tests::{
    EQ, FUNCTIONS, LT, PLUS, fetches, int, op, param, plan, result, rows, select, series, var,
};

fn outer(attnum: i16) -> Node {
    var(teseladb_rel_nodes::OUTER_VAR, attnum)
}

fn scan(width: i16) -> Scan {
    Scan { plan: plan((1..=width).map(|i| var(1, i)).collect()), scanrelid: 1 }
}

fn values(lists: &[&[i32]]) -> Node {
    let list = |l: &&[i32]| Node::List(l.iter().map(|n| int(*n)).collect());
    let values_lists = lists.iter().map(list).collect();
    ValuesScan { scan: scan(lists[0].len() as i16), values_lists }.into()
}

fn some(rows: &[&[i32]]) -> Vec<Vec<Option<i32>>> {
    rows.iter().map(|r| r.iter().map(|n| Some(*n)).collect()).collect()
}

fn limit(child: Node, offset: Option<Node>, count: Option<Node>) -> Limit {
    let mut plan = plan(vec![outer(1), outer(2)]);
    plan.lefttree = Some(child);
    Limit { plan, limit_offset: offset, limit_count: count, ..Limit::default() }
}

fn big(value: i64) -> Option<Node> {
    let constvalue = Some(value.into());
    Some(Const { consttype: t::INT8OID, constvalue, ..Const::default() }.into())
}

const PAIRS: &[&[i32]] = &[&[1, 1], &[2, 1], &[3, 2], &[4, 2], &[5, 2], &[6, 3]];

#[test]
fn a_window_of_rows_and_the_way_back() {
    let mut kit = Kit::new(FUNCTIONS);
    let tree = limit(values(PAIRS), big(1), big(3));
    let steps = [(2, true), (1, false), (5, true), (2, false), (9, false), (1, true)];
    let all = fetches(&mut kit, select(tree, vec![], 0), &steps).unwrap();
    assert_eq!(all, some(&[&[2, 3], &[2], &[3, 4], &[4, 3], &[2], &[2]]));
    // The rows end before the window.
    let tree = limit(values(PAIRS), big(4), None);
    let all = fetches(&mut kit, select(tree, vec![], 0), &[(5, true), (1, false), (5, false)]);
    assert_eq!(all.unwrap(), some(&[&[5, 6], &[6], &[5]]));
}

#[test]
fn the_limits_that_give_nothing_and_those_that_fail() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut run =
        |offset, count| rows(&mut kit, select(limit(values(PAIRS), offset, count), vec![], 0));
    assert_eq!(run(None, big(0)), Ok(vec![]));
    assert_eq!(run(big(6), big(1)), Ok(vec![]));
    let null = Const { consttype: t::INT8OID, ..Const::default() };
    assert_eq!(run(Some(null.clone().into()), Some(null.into())).unwrap().len(), 6);
    let error = run(None, big(-1)).unwrap_err();
    assert_eq!(error.code, states::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE);
    assert_eq!(error.message, "LIMIT must not be negative");
    let error = run(big(-1), None).unwrap_err();
    assert_eq!(error.code, states::INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE);
    assert_eq!(error.message, "OFFSET must not be negative");
}

#[test]
fn the_rows_equal_to_the_last_one_come_too() {
    let mut kit = Kit::new(FUNCTIONS);
    let tree = Limit {
        limit_option: LimitOption::LimitOptionWithTies,
        uniq_num_cols: 1,
        uniq_col_idx: vec![2],
        uniq_operators: vec![Oid(EQ)],
        uniq_collations: vec![Oid::INVALID],
        ..limit(values(PAIRS), None, big(3))
    };
    let all = rows(&mut kit, select(tree, vec![], 0));
    assert_eq!(all, Ok(some(&PAIRS[..5])));
}

fn functions(list: Vec<RangeTblFunction>, width: i16, funcordinality: bool) -> FunctionScan {
    let functions = list.into_iter().map(Node::from).collect();
    FunctionScan { scan: scan(width), functions, funcordinality }
}

fn one_column(funcexpr: Node) -> RangeTblFunction {
    RangeTblFunction { funcexpr: Some(funcexpr), funccolcount: 1, ..Default::default() }
}

#[test]
fn functions_side_by_side() {
    let mut kit = Kit::new(FUNCTIONS);
    let one = functions(vec![one_column(series(int(1), int(3)))], 1, false);
    let steps = [(0, true), (2, false), (1, true)];
    let all = fetches(&mut kit, select(one, vec![], 0), &steps).unwrap();
    assert_eq!(all, some(&[&[1, 2, 3], &[3, 2], &[3]]));
    let list = vec![one_column(series(int(1), int(3))), one_column(series(int(10), int(11)))];
    let mut tree = functions(list, 2, true);
    tree.scan.plan = plan(vec![var(1, 1), var(1, 2), {
        let mut ordinal = var(1, 3);
        if let Node::Var(ordinal) = &mut ordinal {
            ordinal.vartype = t::INT8OID;
        }
        ordinal
    }]);
    let mut wanted = some(&[&[1, 10, 1], &[2, 11, 2], &[3, 0, 3]]);
    wanted[2][1] = None;
    assert_eq!(rows(&mut kit, select(tree, vec![], 0)), Ok(wanted));
    // A strict function has no rows for a null, and one that gives no set gives its value.
    let tree = functions(vec![one_column(series(int(1), int(None)))], 1, false);
    assert_eq!(rows(&mut kit, select(tree, vec![], 0)), Ok(vec![]));
    let tree = functions(vec![one_column(op(PLUS, int(1), int(2)))], 1, false);
    assert_eq!(rows(&mut kit, select(tree, vec![], 0)), Ok(some(&[&[3]])));
}

/// A function that gives all its rows at once: a column of numbers, or two when the text is `2`.
const RECORDS: (&str, PgFn) = ("json_to_recordset", |_, call| {
    let wide = call.arg(0)?.as_bytes()? == b"2";
    let row = |n: i32| Row(vec![Some(n.into()); if wide { 2 } else { 1 }]);
    if wide {
        let column = teseladb_rel_core::Attribute::new("x", t::INT4OID, -1, Oid::INVALID);
        let desc = teseladb_rel_core::TupleDesc::new(vec![column.clone(), column]);
        call.state.set.desc = Some(std::rc::Rc::new(desc));
    }
    call.state.set.rows = Some(vec![row(4), row(5)]);
    Ok(None)
});

fn records(text: &str) -> Node {
    let constvalue = Some(Datum::text(text));
    let arg = Const { consttype: t::JSONOID, constvalue, ..Const::default() };
    FuncExpr {
        funcid: f::F_JSON_TO_RECORDSET,
        funcresulttype: t::RECORDOID,
        funcretset: true,
        args: vec![arg.into()],
        ..FuncExpr::default()
    }
    .into()
}

#[test]
fn the_columns_of_a_record_are_those_the_statement_says() {
    let mut kit = Kit::new(&[RECORDS]);
    let mut run = |text, type_oid| {
        let name = Node::String("a".into());
        let function = RangeTblFunction {
            funccolnames: vec![name],
            funccoltypes: vec![Node::OidItem(type_oid)],
            funccoltypmods: vec![Node::IntItem(-1)],
            funccolcollations: vec![Node::OidItem(Oid::INVALID)],
            ..one_column(records(text))
        };
        rows(&mut kit, select(functions(vec![function], 1, false), vec![], 0))
    };
    assert_eq!(run("1", t::INT4OID), Ok(some(&[&[4], &[5]])));
    let error = run("2", t::INT4OID).unwrap_err();
    let text = "function return row and query-specified return row do not match";
    assert_eq!((error.code, &*error.message), (states::DATATYPE_MISMATCH, text));
    let detail = "Returned row contains 2 attributes, but query expects 1.";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
}

fn project(list: Vec<Node>) -> ProjectSet {
    let plan = Plan { lefttree: Some(values(&[&[1], &[2]])), ..plan(list) };
    ProjectSet { plan }
}

#[test]
fn functions_that_return_rows_in_a_target_list() {
    let mut kit = Kit::new(FUNCTIONS);
    let list = vec![series(int(1), outer(1)), series(int(10), int(11)), outer(1)];
    let all = rows(&mut kit, select(project(list), vec![], 0));
    let mut wanted = some(&[&[1, 10, 1], &[0, 11, 1], &[1, 10, 2], &[2, 11, 2]]);
    wanted[1][0] = None;
    assert_eq!(all, Ok(wanted));
    // A row for which no function gives anything is not there.
    let list = vec![series(int(2), outer(1)), int(7)];
    let all = rows(&mut kit, select(project(list), vec![], 0));
    assert_eq!(all, Ok(some(&[&[2, 7]])));
    let mut kit = Kit::new(&[RECORDS]);
    let error = rows(&mut kit, select(project(vec![records("1")]), vec![], 0)).unwrap_err();
    let text = "function returning setof record called in context that cannot accept type record";
    assert_eq!((error.code, &*error.message), (states::FEATURE_NOT_SUPPORTED, text));
}

fn append(children: Vec<Node>) -> Append {
    Append {
        plan: plan(vec![outer(1)]),
        appendplans: children,
        part_prune_index: -1,
        ..Default::default()
    }
}

#[test]
fn plans_one_after_another() {
    let mut kit = Kit::new(FUNCTIONS);
    let empty = result(vec![int(1)], Some(super::tests::boolean(false)));
    let tree = append(vec![values(&[&[1], &[2]]), empty.into(), values(&[&[3]])]);
    let steps = [(0, true), (2, false), (0, true), (0, false)];
    let all = fetches(&mut kit, select(tree, vec![], 0), &steps).unwrap();
    assert_eq!(all, some(&[&[1, 2, 3], &[3, 2], &[3], &[3, 2, 1]]));
}

#[test]
fn plans_in_order_make_one_in_order() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut run = |operator, nulls_first, children| {
        let tree = MergeAppend {
            plan: plan(vec![outer(1)]),
            mergeplans: children,
            num_cols: 1,
            sort_col_idx: vec![1],
            sort_operators: vec![Oid(operator)],
            collations: vec![Oid::INVALID],
            nulls_first: vec![nulls_first],
            part_prune_index: -1,
            ..Default::default()
        };
        rows(&mut kit, select(tree, vec![], 0)).unwrap()
    };
    let up = vec![values(&[&[1], &[4], &[9]]), values(&[&[2], &[4]]), values(&[&[0]])];
    assert_eq!(run(LT, false, up), some(&[&[0], &[1], &[2], &[4], &[4], &[9]]));
    let null = result(vec![int(None)], None);
    let down = vec![values(&[&[9], &[1]]), null.into(), values(&[&[5]])];
    let mut wanted = some(&[&[0], &[9], &[5], &[1]]);
    wanted[0][0] = None;
    assert_eq!(run(super::tests::GT, true, down), wanted);
}

/// A table partitioned by `a`, with a partition for 1 and another for 2, each with its rows.
fn partitions(kit: &mut Kit) -> (Oid, Vec<Oid>) {
    let columns = [("a", t::INT4OID)];
    let table = kit.partitioned("p", &columns, PARTITION_STRATEGY_LIST, &[1]);
    let of = |n: i32| PartitionBoundSpec {
        strategy: PARTITION_STRATEGY_LIST,
        listdatums: vec![int(n)],
        ..Default::default()
    };
    let parts: Vec<_> =
        (1..=2).map(|n| kit.partition(table, &format!("p{n}"), &columns, of(n))).collect();
    for (n, part) in (1..).zip(&parts) {
        kit.rows(*part, vec![vec![Some(n.into())]; n as usize]);
    }
    (table, parts)
}

/// Reads the partitions where `a` is what the expression gives.
fn pruned(kit: &mut Kit, value: Node, starting: bool) -> Vec<Vec<Option<i32>>> {
    let stmt = pruning(kit, value, starting);
    rows(kit, stmt).unwrap()
}

fn pruning(kit: &mut Kit, value: Node, starting: bool) -> PlannedStmt {
    let (table, parts) = partitions(kit);
    let steps = vec![Node::from(PartitionPruneStepOp {
        step: PartitionPruneStep { step_id: 0 },
        opstrategy: 3,
        exprs: vec![value],
        cmpfns: vec![Node::OidItem(f::F_BTINT4CMP)],
        ..Default::default()
    })];
    let level = PartitionedRelPruneInfo {
        rtindex: 1,
        present_parts: [0, 1].into_iter().collect(),
        nparts: 2,
        subplan_map: vec![0, 1],
        subpart_map: vec![-1, -1],
        leafpart_rti_map: vec![2, 3],
        relid_map: parts.clone(),
        initial_pruning_steps: if starting { steps.clone() } else { vec![] },
        exec_pruning_steps: if starting { vec![] } else { steps },
        execparamids: if starting { Default::default() } else { [0].into_iter().collect() },
    };
    let info = PartitionPruneInfo {
        prune_infos: vec![Node::List(vec![level.into()])],
        ..Default::default()
    };
    let read = |i: u32| -> Node {
        let plan = plan(vec![var(i as i32, 1)]);
        SeqScan { scan: Scan { plan, scanrelid: i } }.into()
    };
    let mut tree = append(vec![read(2), read(3)]);
    tree.part_prune_index = 0;
    let init = teseladb_rel_nodes::SubPlan {
        is_init_plan: true,
        set_param: vec![Node::IntItem(0)],
        ..super::tests::sublink(teseladb_rel_nodes::SubLinkType::ExprSublink)
    };
    tree.plan.init_plan = vec![init.into()];
    let entry = |relid| RangeTblEntry { relid, ..Default::default() }.into();
    PlannedStmt {
        rtable: [table].into_iter().chain(parts).map(entry).collect(),
        part_prune_infos: vec![info.into()],
        ..select(tree, vec![result(vec![int(1)], None).into()], 1)
    }
}

#[test]
fn the_partitions_without_rows_for_a_condition_are_not_read() {
    let mut kit = Kit::new(FUNCTIONS);
    assert_eq!(pruned(&mut kit, op(PLUS, int(1), int(1)), true), some(&[&[2], &[2]]));
    let mut kit = Kit::new(FUNCTIONS);
    assert_eq!(pruned(&mut kit, op(PLUS, param(0, t::INT4OID), int(0)), false), some(&[&[1]]));
    let mut kit = Kit::new(FUNCTIONS);
    assert_eq!(pruned(&mut kit, op(PLUS, param(0, t::INT4OID), int(9)), false), some(&[]));
}

/// The functions of paths, for documents that are lists of numbers: an item is a byte, and the path `*` gives the items of
/// a list while `+` gives as many items as the number says.
const PATHS: &[(&str, PgFn)] = &[
    ("JsonPathQuery", |_, call| {
        let (document, path) = (call.arg(0)?.as_bytes()?, call.arg(1)?.as_bytes()?);
        let items: Vec<u8> = match path {
            b"*" => document.to_vec(),
            _ => (1..=document[0]).map(|n| n * 10).collect(),
        };
        call.state.set.done = items.is_empty();
        Ok(Some(Datum::from(items)))
    }),
    ("jsonb_array_elements", |_, call| {
        let items = call.arg(0)?.as_bytes()?.to_vec();
        let row = |b: u8| Row(vec![Some(Datum::from(vec![b]))]);
        call.state.set.rows = Some(items.into_iter().map(row).collect());
        Ok(None)
    }),
    ("jsonb_int4", |_, call| Ok(Some(i32::from(call.arg(0)?.as_bytes()?[0]).into()))),
];

#[test]
fn the_rows_of_a_document_with_paths_inside_of_paths() {
    let mut kit = Kit::new(PATHS);
    let bytes = |consttype, value: &[u8]| Const {
        consttype,
        constvalue: Some(Datum::from(value.to_vec())),
        ..Const::default()
    };
    let path = |text: &str, columns: (i32, i32), child| JsonTablePathScan {
        path: Some(Box::new(JsonTablePath {
            value: Some(Box::new(bytes(t::JSONPATHOID, text.as_bytes()))),
            ..Default::default()
        })),
        col_min: columns.0,
        col_max: columns.1,
        child,
        ..Default::default()
    };
    let item = || -> Node {
        let current =
            teseladb_rel_nodes::CaseTestExpr { type_id: t::JSONBOID, ..Default::default() };
        FuncExpr {
            funcid: f::F_INT4_JSONB,
            funcresulttype: t::INT4OID,
            args: vec![current.into()],
            ..FuncExpr::default()
        }
        .into()
    };
    let name = |n: &str| Node::String(n.into());
    let inner = path("+", (2, 3), None);
    let document = bytes(t::JSONBOID, &[2, 0]);
    let tablefunc = TableFunc {
        functype: TableFuncType::TftJsonTable,
        docexpr: Some(
            JsonExpr { formatted_expr: Some(document.into()), ..Default::default() }.into(),
        ),
        colnames: ["id", "a", "j", "b"].iter().map(|n| name(n)).collect(),
        coltypes: vec![Node::OidItem(t::INT4OID); 4],
        coltypmods: vec![Node::IntItem(-1); 4],
        colcollations: vec![Node::OidItem(Oid::INVALID); 4],
        colvalexprs: vec![Node::Null, item(), Node::Null, item()],
        plan: Some(path("*", (0, 1), Some(inner.into())).into()),
        ordinalitycol: -1,
        ..Default::default()
    };
    let tree = TableFuncScan { scan: scan(4), tablefunc: Some(Box::new(tablefunc)) };
    let mut wanted = some(&[&[1, 2, 1, 10], &[1, 2, 2, 20], &[2, 0, 0, 0]]);
    (wanted[2][2], wanted[2][3]) = (None, None);
    assert_eq!(rows(&mut kit, select(tree, vec![], 0)), Ok(wanted));
}

/// Two rows whose second column has no text in the last one.
const XML: &[(&str, PgFn)] = &[
    ("xmltable", |_, call| {
        // The document, the path of the rows, no names, and a path and a type for each of three columns.
        assert_eq!(call.args.len(), 9);
        assert_eq!((call.args[3].clone(), call.arg(5)?.as_str()?), (None, "a"));
        let text = |t: &str| Some(Datum::text(t));
        let row = |b| Row(vec![None, text("4"), b]);
        call.state.set.rows = Some(vec![row(text("5")), row(None)]);
        Ok(None)
    }),
    ("int4in", |_, call| Ok(Some(call.arg(0)?.as_str()?.parse::<i32>().unwrap().into()))),
];

fn xml(default: Node, not_null: bool, path: Option<&str>) -> TableFuncScan {
    let text = |value: Option<&str>| -> Node {
        let constvalue = value.map(Datum::text);
        Const { consttype: t::TEXTOID, constvalue, ..Const::default() }.into()
    };
    let name = |n: &str| Node::String(n.into());
    let tablefunc = TableFunc {
        functype: TableFuncType::TftXmltable,
        docexpr: Some(text(Some("<r/>"))),
        rowexpr: Some(text(path)),
        colnames: ["n", "a", "b"].iter().map(|n| name(n)).collect(),
        coltypes: vec![Node::OidItem(t::INT4OID); 3],
        coltypmods: vec![Node::IntItem(-1); 3],
        colcollations: vec![Node::OidItem(Oid::INVALID); 3],
        colexprs: vec![Node::Null; 3],
        coldefexprs: vec![Node::Null, Node::Null, default],
        notnulls: if not_null { [2].into_iter().collect() } else { Default::default() },
        ordinalitycol: 0,
        ..Default::default()
    };
    TableFuncScan { scan: scan(3), tablefunc: Some(Box::new(tablefunc)) }
}

#[test]
fn the_rows_of_an_xml_document() {
    let mut kit = Kit::new(XML);
    let mut run = |tree: TableFuncScan| rows(&mut kit, select(tree, vec![], 0));
    assert_eq!(run(xml(int(8), true, Some("/r"))), Ok(some(&[&[1, 4, 5], &[2, 4, 8]])));
    let error = run(xml(Node::Null, true, Some("/r"))).unwrap_err();
    assert_eq!(error.message, "null is not allowed in column \"b\"");
    let error = run(xml(Node::Null, false, None)).unwrap_err();
    assert_eq!(error.message, "row filter expression must not be null");
    assert_eq!(error.code, states::NULL_VALUE_NOT_ALLOWED);
}

#[test]
fn a_plan_that_is_shown_without_parameters_has_all_its_partitions() {
    let kept = |value: i32, starting, purpose| {
        let mut kit = Kit::new(FUNCTIONS);
        let stmt = pruning(&mut kit, op(PLUS, int(value), int(0)), starting);
        shown(&mut kit, stmt, purpose).unwrap().nodes[&0].facts.kept.clone()
    };
    assert_eq!(kept(2, true, Purpose::Show), Some(vec![1]));
    assert_eq!(kept(9, true, Purpose::Show), Some(vec![]));
    assert_eq!(kept(2, false, Purpose::Show), Some(vec![0, 1]));
    assert_eq!(kept(2, true, Purpose::ShowGeneric), Some(vec![0, 1]));
    assert_eq!(kept(2, false, Purpose::ShowGeneric), Some(vec![0, 1]));
}

#[test]
fn a_column_that_a_function_no_longer_gives() {
    let mut kit = Kit::new(&[RECORDS]);
    let mut run = |attnum, vartype| {
        let names = ["a", "b"].map(|n| Node::String(n.into()));
        let function = RangeTblFunction {
            funccolnames: names.to_vec(),
            funccoltypes: vec![Node::OidItem(t::INT4OID); 2],
            funccoltypmods: vec![Node::IntItem(-1); 2],
            funccolcollations: vec![Node::OidItem(Oid::INVALID); 2],
            funccolcount: 2,
            ..one_column(records("2"))
        };
        let mut tree = functions(vec![function], 2, false);
        let mut column = var(1, attnum);
        if let Node::Var(column) = &mut column {
            column.vartype = vartype;
        }
        tree.scan.plan = plan(vec![column]);
        rows(&mut kit, select(tree, vec![], 0))
    };
    assert_eq!(run(2, t::INT4OID), Ok(some(&[&[4], &[5]])));
    let error = run(2, t::INT8OID).unwrap_err();
    let text = "attribute 2 of type record has wrong type";
    assert_eq!((error.code, &*error.message), (states::DATATYPE_MISMATCH, text));
    let detail = "Table has type int4, but query expects int8.";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
    let error = run(3, t::INT4OID).unwrap_err();
    assert_eq!(error.message, "attribute number 3 exceeds number of columns 2");
}

#[test]
fn a_column_dropped_since_the_plan_was_made() {
    let mut kit = Kit::new(FUNCTIONS);
    let table = kit.table("t", &[("a", t::INT4OID), ("b", t::INT4OID)], &[]);
    kit.rows(table, vec![vec![Some(1.into()), Some(2.into())]]);
    let mut desc = (*kit.session.relation(table).unwrap().desc).clone();
    desc.attributes[1].dropped = true;
    desc.type_oid = Oid::INVALID;
    let es = Rc::new(EState::new(Rc::new(PlannedStmt::default()), Rc::new([])));
    let env = Env { scan: Some(Rc::new(desc)), ..Env::new(&es) };
    let mut projection = Projection::new(&mut kit.session, &env, &plan(vec![var(1, 2)]).targetlist);
    let slot = Slot::new(Row(vec![Some(1.into()), None]));
    let cx = Context::new(&es).scan(&slot);
    let error = projection.as_mut().unwrap().row(&mut kit.session, &cx).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_COLUMN);
    assert_eq!(error.message, "attribute 2 of type record has been dropped");
}
