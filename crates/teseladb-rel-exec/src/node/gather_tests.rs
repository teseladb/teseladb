//! Parts of a plan run by several sessions at once. Each worker is a thread with its own session, whose tables have the same
//! rows, and what goes between them goes through channels.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{Oid, PgFn, Session, SqlError, SqlResult};
use teseladb_rel_nodes::exchange::{Arrival, Carrier, Team, WINDOW};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::pipeline::{Collect, Launches};
use teseladb_rel_nodes::{
    Agg, AggSplit, AggStrategy, Aggref, Append, BitmapHeapScan, BitmapIndexScan, Gather,
    GatherMerge, IndexScan, JoinType, Limit, Material, NestLoop, Node, Plan, PlannedStmt,
    ResultPlan, Scan, ScanDirection, SubLinkType, SubPlan, Var,
};
use teseladb_rel_testkit::Kit;

use super::agg::tests::{count_and_sum, group, kit_with, text};
use super::crew::Crew;
use super::join_tests::join;
use super::scan_tests::{classes, key};
use super::sort_tests::{INNER, OUTER, hash_join, over, read, sort, statement, table};
use super::tests::{EQ, GT, LT, PLUS, fetches, int, op, param, plan, result, rows, sublink, var};
use crate::instrument::tests::{COUNTS, counts, measured};

pub(super) const ROWS: i32 = 12_000;

/// `t (a, b)` with `a` from 1 and `b` the remainder by 7, which every session has.
pub(super) fn numbers() -> Kit {
    with(&[]).0
}

/// The same with some functions changed, and its table and the index of it.
pub(super) fn with(functions: &[(&'static str, PgFn)]) -> (Kit, [Oid; 2]) {
    let mut kit = kit_with(functions);
    let list: Vec<_> = (1..=ROWS).map(|a| [Some(a), Some(a % 7)]).collect();
    let table = table(&mut kit, "t", &list);
    let index = kit.index(table, "t_a_b", &[1, 2], false);
    classes(&mut kit, index, &[Oid(1978), Oid(1978)]);
    (kit, [table, index])
}

pub(super) fn ready(free: usize) -> (Kit, Crew, [Oid; 2]) {
    let (mut kit, tables) = with(&[]);
    let crew = Crew::hire(&mut kit, numbers, free);
    (kit, crew, tables)
}

fn aware(mut node: Node) -> Node {
    node.plan_mut().unwrap().parallel_aware = true;
    node
}

pub(super) fn part(qual: Vec<Node>) -> Node {
    aware(read(1, qual))
}

pub(super) fn gather(child: Node) -> Gather {
    let list = columns(&child);
    let plan = Plan { targetlist: list, ..over(child) };
    Gather { plan, num_workers: 3, rescan_param: -1, ..Gather::default() }
}

/// All the columns of a child.
pub(super) fn columns(child: &Node) -> Vec<Node> {
    let kind = |entry: &Node| match entry {
        Node::TargetEntry(entry) => match entry.expr.as_ref().unwrap() {
            Node::Aggref(of) if of.aggsplit != AggSplit::AggsplitSimple => t::INT8OID,
            _ => t::INT4OID,
        },
        _ => panic!("an entry"),
    };
    let column = |(vartype, varattno)| {
        Var { varno: OUTER, varattno, vartype, vartypmod: -1, ..Var::default() }.into()
    };
    let list = &child.plan().unwrap().targetlist;
    super::tests::targets(list.iter().map(kind).zip(1..).map(column).collect())
}

pub(super) fn parallel(tables: &[Oid], tree: impl Into<Node>, params: usize) -> PlannedStmt {
    PlannedStmt { parallel_mode_needed: true, ..statement(tables, tree.into(), params) }
}

pub(super) fn sorted(kit: &mut Kit, stmt: PlannedStmt) -> Vec<i32> {
    let mut all: Vec<_> = rows(kit, stmt).unwrap().into_iter().map(|r| r[0].unwrap()).collect();
    all.sort_unstable();
    all
}

#[test]
fn each_row_of_a_table_is_given_once() {
    let wanted: Vec<_> = (1..=ROWS).collect();
    for (free, leads) in [(3, true), (3, false), (2, true), (1, false), (0, true)] {
        let (mut kit, crew, tables) = ready(free);
        let on = if leads { "on" } else { "off" };
        kit.session.guc.set("parallel_leader_participation", on);
        assert!(sorted(&mut kit, parallel(&tables, gather(part(vec![])), 0)) == wanted);
        assert_eq!(crew.launches(), 1);
        let most = crew.most();
        // The last frame says what it did.
        assert!(most <= WINDOW as i64 + 200, "{most}");
        assert!(leads || most > WINDOW as i64 / 2, "{most}");
    }
}

#[test]
fn the_other_scans_are_divided_too() {
    let (mut kit, crew, tables) = ready(3);
    let scan = |list| Scan { plan: plan(list), scanrelid: 1 };
    let above = |n| vec![op(GT, key(1), int(n))];
    let index = IndexScan {
        scan: scan(vec![var(1, 1)]),
        indexid: tables[1],
        indexqual: above(100),
        indexqualorig: vec![op(GT, var(1, 1), int(100))],
        indexorderdir: ScanDirection::ForwardScanDirection,
        ..Default::default()
    };
    let wanted: Vec<_> = (101..=ROWS).collect();
    assert!(sorted(&mut kit, parallel(&tables, gather(aware(index.clone().into())), 0)) == wanted);
    // One that does not know of the others gives everything in each session.
    let all = sorted(&mut kit, parallel(&tables, gather(index.into()), 0));
    assert_eq!(all.len(), 4 * wanted.len());
    for work_mem in ["4096", "64"] {
        kit.session.guc.set("work_mem", work_mem);
        let source = BitmapIndexScan {
            scan: scan(vec![]),
            indexid: tables[1],
            indexqual: above(100),
            ..Default::default()
        };
        let mut heap = scan(vec![var(1, 1)]);
        heap.plan.lefttree = Some(source.into());
        let bitmapqualorig = vec![op(GT, var(1, 1), int(100))];
        let tree = aware(BitmapHeapScan { scan: heap, bitmapqualorig }.into());
        assert!(sorted(&mut kit, parallel(&tables, gather(tree), 0)) == wanted);
    }
    assert_eq!(crew.failed(), 0);
}

#[test]
fn the_plans_of_an_addition_are_divided() {
    let (mut kit, _, tables) = ready(3);
    let few = |n: i32| read(1, vec![op(LT, var(1, 1), int(n))]);
    let more = || part(vec![op(GT, var(1, 1), int(ROWS - 50))]);
    let list = vec![var(OUTER, 1), var(OUTER, 2)];
    let tree = Append {
        plan: Plan { targetlist: super::tests::targets(list), ..Plan::default() },
        appendplans: vec![few(10), few(20), few(30), few(40), few(50), more()],
        first_partial_plan: 5,
        part_prune_index: -1,
        ..Append::default()
    };
    let mut wanted: Vec<_> = [10, 20, 30, 40, 50].into_iter().flat_map(|n| 1..n).collect();
    wanted.extend(ROWS - 49..=ROWS);
    wanted.sort_unstable();
    assert_eq!(sorted(&mut kit, parallel(&tables, gather(aware(tree.into())), 0)), wanted);
}

fn in_two_parts(split: AggSplit) -> impl Fn(Aggref, i16) -> Node {
    move |of, column| {
        let vartype = of.aggtype;
        let var = Var { varno: OUTER, varattno: column, vartype, vartypmod: -1, ..Var::default() };
        let args = super::tests::targets(vec![var.into()]);
        let first = split == AggSplit::AggsplitInitialSerial;
        let (args, aggstar) = if first { (of.args.clone(), of.aggstar) } else { (args, false) };
        Aggref { aggsplit: split, args, aggstar, ..of }.into()
    }
}

#[test]
fn an_aggregation_is_the_same_with_workers() {
    let (mut kit, _, tables) = ready(3);
    let both = || {
        count_and_sum(1).into_iter().map(|n| match n {
            Node::Aggref(of) => *of,
            _ => panic!("an aggregate"),
        })
    };
    let (first, last) = (AggSplit::AggsplitInitialSerial, AggSplit::AggsplitFinalDeserial);
    let columns = |split| {
        let part = in_two_parts(split);
        let mut list = vec![var(OUTER, if split == first { 2 } else { 1 })];
        list.extend(both().zip(2..).map(|(of, column)| part(of, column)));
        list
    };
    let one = group(read(1, vec![]), AggStrategy::AggHashed, &[2], {
        let mut list = vec![var(OUTER, 2)];
        list.extend(count_and_sum(1));
        list
    });
    let mut wanted = text(&mut kit, statement(&tables, one.into(), 0)).unwrap();
    wanted.sort_unstable();
    assert_eq!(wanted.len(), 7);
    let lower = group(part(vec![]), AggStrategy::AggHashed, &[2], columns(first));
    let lower = Agg { aggsplit: first, ..lower };
    let upper = group(gather(lower.into()).into(), AggStrategy::AggHashed, &[1], columns(last));
    let tree = Agg { aggsplit: last, ..upper };
    let mut all = text(&mut kit, parallel(&tables, tree, 0)).unwrap();
    all.sort_unstable();
    assert_eq!(all, wanted);
}

#[test]
fn a_join_is_the_same_with_workers() {
    let small = |table| read(table, vec![op(LT, var(table as i32, 1), int(6))]);
    let list = || vec![var(OUTER, 1), var(INNER, 2)];
    let few = || op(LT, var(1, 1), int(100));
    for (kind, together, launched) in [
        (JoinType::JoinInner, false, 3),
        (JoinType::JoinLeft, false, 3),
        (JoinType::JoinInner, true, 3),
        (JoinType::JoinLeft, true, 3),
        // The rows without a match are of all the sessions together.
        (JoinType::JoinFull, true, 0),
    ] {
        let (mut kit, _, tables) = ready(3);
        let tables = [tables[0]; 2];
        let tree = |outer, inner| hash_join((outer, 2), (inner, 1), kind, list());
        let mut wanted =
            rows(&mut kit, statement(&tables, tree(read(1, vec![few()]), small(2)).into(), 0))
                .unwrap();
        wanted.sort_unstable();
        let mut join = tree(part(vec![few()]), if together { aware(small(2)) } else { small(2) });
        if together {
            join.join.plan.parallel_aware = true;
            aware_hash(&mut join.join.plan);
        }
        let stmt = parallel(&tables, gather(join.into()), 0);
        let mut all = rows(&mut kit, stmt.clone()).unwrap();
        all.sort_unstable();
        assert_eq!(all, wanted, "{kind:?} {together}");
        let report = measured(&mut kit, stmt, COUNTS);
        assert_eq!(report.nodes[&0].facts.detail, Detail::Launched(launched));
    }
}

fn aware_hash(plan: &mut Plan) {
    plan.righttree.as_mut().unwrap().plan_mut().unwrap().parallel_aware = true;
}

fn merge(child: Node) -> GatherMerge {
    GatherMerge {
        plan: over(child),
        num_workers: 3,
        rescan_param: -1,
        num_cols: 1,
        sort_col_idx: vec![1],
        sort_operators: vec![Oid(GT)],
        collations: vec![Oid::INVALID],
        nulls_first: vec![true],
        ..GatherMerge::default()
    }
}

#[test]
fn the_order_of_each_session_is_that_of_all() {
    let wanted: Vec<_> = (1..=ROWS).rev().collect();
    for (free, leads) in [(3, "on"), (3, "off"), (0, "off")] {
        let (mut kit, crew, tables) = ready(free);
        kit.session.guc.set("parallel_leader_participation", leads);
        let tree = merge(sort(part(vec![]), &[(1, GT)]).into());
        let all = rows(&mut kit, parallel(&tables, tree, 0)).unwrap();
        assert!(all.into_iter().map(|r| r[0].unwrap()).eq(wanted.iter().copied()));
        assert!(crew.most() <= WINDOW as i64 + 200);
    }
}

#[test]
fn the_numbers_of_the_workers_are_in_those_of_the_plan() {
    let (mut kit, _, tables) = ready(3);
    let tree = gather(part(vec![op(EQ, var(1, 2), int(0))]));
    let report = measured(&mut kit, parallel(&tables, tree.clone(), 0), COUNTS);
    let given = u64::from(ROWS as u32 / 7);
    assert_eq!(counts(&report.nodes[&0]), (given, 1));
    let scan = &report.nodes[&1];
    assert_eq!(counts(scan), (given, 4));
    assert_eq!(scan.facts.filtered, [ROWS as u64 - given, 0]);
    assert_eq!(scan.workers.len(), 3);
    assert_eq!(scan.workers.iter().map(|w| w.loops).collect::<Vec<_>>(), [1; 3]);
    let of_workers: u64 = scan.workers.iter().map(|w| w.rows + w.facts.filtered[0]).sum();
    assert_eq!(of_workers, 3 * ROWS as u64 / 4);
    // One worker has it all.
    let tree = Gather { num_workers: 1, single_copy: true, ..tree };
    let report = measured(&mut kit, parallel(&tables, tree, 0), COUNTS);
    assert_eq!(counts(&report.nodes[&1]), (given, 1));
    assert_eq!(report.nodes[&1].workers.len(), 1);
}

#[test]
fn the_workers_stop_when_no_more_rows_are_wanted() {
    let (mut kit, crew, tables) = ready(3);
    let limited = |child: Node, count| {
        Node::from(Limit { plan: over(child), limit_count: Some(count), ..Limit::default() })
    };
    let few = || {
        let constvalue = Some(5i64.into());
        teseladb_rel_nodes::Const { consttype: t::INT8OID, constvalue, ..Default::default() }.into()
    };
    let tree = limited(gather(part(vec![])).into(), few());
    assert_eq!(sorted(&mut kit, parallel(&tables, tree, 0)).len(), 5);
    // Below something that keeps the limit from being known.
    let material = Material { plan: over(gather(part(vec![])).into()) };
    assert_eq!(sorted(&mut kit, parallel(&tables, limited(material.into(), few()), 0)).len(), 5);
    let merged = merge(sort(part(vec![]), &[(1, GT)]).into());
    let all = rows(&mut kit, parallel(&tables, limited(merged.into(), few()), 0)).unwrap();
    assert_eq!(
        all.iter().map(|r| r[0].unwrap()).collect::<Vec<_>>(),
        (ROWS - 4..=ROWS).rev().collect::<Vec<_>>()
    );
    assert_eq!((crew.launches(), crew.failed()), (3, 0));
}

#[test]
fn a_plan_that_may_stop_halfway_has_no_workers() {
    let (mut kit, crew, tables) = ready(3);
    let stmt = parallel(&tables, gather(part(vec![])), 0);
    let all = fetches(&mut kit, stmt, &[(2, true), (0, true)]).unwrap();
    assert_eq!((all[0].len(), all[1].len()), (2, ROWS as usize - 2));
    let stmt = statement(&tables, gather(part(vec![])).into(), 0);
    assert_eq!(rows(&mut kit, stmt).unwrap().len(), ROWS as usize);
    assert_eq!(crew.launches(), 0);
}

#[test]
fn an_error_of_a_worker_is_that_of_the_statement() {
    let (mut kit, _, tables) = ready(3);
    let failing: fn() -> Kit = || {
        with(&[("int4pl", |_, call| match call.arg_i32(0)? {
            7_003 => Err(SqlError::internal("it is broken").detail("very")),
            n => Ok(Some((n + call.arg_i32(1)?).into())),
        })])
        .0
    };
    Crew::hire(&mut kit, failing, 3);
    kit.session.guc.set("parallel_leader_participation", "off");
    let tree = || {
        let list = vec![op(PLUS, var(OUTER, 1), int(1))];
        let plan = Plan { lefttree: Some(part(vec![])), ..plan(list) };
        gather(ResultPlan { plan, ..ResultPlan::default() }.into())
    };
    let error = rows(&mut kit, parallel(&tables, tree(), 0)).unwrap_err();
    assert_eq!((&*error.message, error.fields.detail.as_deref()), ("it is broken", Some("very")));
    assert_eq!(error.fields.context, ["parallel worker"]);
    kit.session.guc.set("debug_parallel_query", "regress");
    let error = rows(&mut kit, parallel(&tables, tree(), 0)).unwrap_err();
    assert!(error.fields.context.is_empty());
}

#[test]
fn the_workers_know_who_the_client_proved_to_be() {
    let (mut kit, _, tables) = ready(3);
    let knows: fn() -> Kit = || {
        with(&[("int4pl", |s, call| match s.slot::<SystemUser>().0.as_deref() {
            Some("cert:ana") => Ok(Some(call.arg_i32(0)?.into())),
            other => Err(SqlError::internal(format!("{other:?}"))),
        })])
        .0
    };
    let crew = Crew::hire(&mut kit, knows, 3);
    kit.session.guc.set("parallel_leader_participation", "off");
    kit.session.slot::<SystemUser>().0 = Some("cert:ana".to_owned());
    let list = vec![op(PLUS, var(OUTER, 1), int(1))];
    let plan = Plan { lefttree: Some(part(vec![])), ..plan(list) };
    let tree = gather(ResultPlan { plan, ..ResultPlan::default() }.into());
    assert_eq!(sorted(&mut kit, parallel(&tables, tree, 0)).len(), ROWS as usize);
    assert_eq!(crew.failed(), 0);
}

#[test]
fn an_error_of_the_statement_cancels_the_workers() {
    let (mut kit, tables) = with(&[("int4pl", |_, _| Err(SqlError::internal("not here")))]);
    let crew = Crew::hire(&mut kit, numbers, 3);
    let list = vec![op(PLUS, var(OUTER, 1), int(1))];
    let plan = Plan { lefttree: Some(gather(part(vec![])).into()), ..plan(list) };
    let tree = ResultPlan { plan, ..ResultPlan::default() };
    let error = rows(&mut kit, parallel(&tables, tree, 0)).unwrap_err();
    assert_eq!(error.message, "not here");
    assert_eq!(crew.failed(), 3);
}

#[test]
fn the_parameters_go_with_the_work() {
    let (mut kit, crew, tables) = ready(3);
    let mut child = part(vec![op(LT, var(1, 1), param(0, t::INT4OID))]);
    child.plan_mut().unwrap().all_param = [0].into_iter().collect();
    let mut tree = gather(child);
    tree.init_param = [0].into_iter().collect();
    let init = SubPlan {
        is_init_plan: true,
        set_param: vec![Node::IntItem(0)],
        ..sublink(SubLinkType::ExprSublink)
    };
    tree.plan.init_plan = vec![init.into()];
    let mut stmt = parallel(&tables, tree, 1);
    stmt.subplans = vec![result(vec![int(40)], None).into()];
    assert_eq!(sorted(&mut kit, stmt), (1..40).collect::<Vec<_>>());
    assert_eq!((crew.launches(), crew.failed()), (1, 0));
}

/// The workers a plan asked for and those it had, once it ended.
fn launches(kit: &mut Kit, stmt: PlannedStmt) -> (u64, u64) {
    let s = &mut kit.session;
    let mut running = crate::execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    running.run(s, true, 0, &mut Collect::default()).unwrap();
    running.finish(s).unwrap();
    let Launches { wanted, launched } = running.launches();
    (wanted, launched)
}

#[test]
fn a_statement_says_how_many_workers_it_asked_for() {
    for free in [3, 1, 0] {
        let (mut kit, _, tables) = ready(free);
        let stmt = parallel(&tables, gather(part(vec![])), 0);
        assert_eq!(launches(&mut kit, stmt), (3, free as u64));
        let alone = statement(&tables, gather(part(vec![])).into(), 0);
        assert_eq!(launches(&mut kit, alone), (0, 0));
    }
}

#[test]
fn the_workers_start_again_with_the_plan() {
    let (mut kit, crew, tables) = ready(3);
    // The rows of the inner side are read once for each of the three of the outer one.
    let outer = read(1, vec![op(LT, var(1, 1), int(4))]);
    let mut child = part(vec![op(GT, var(1, 1), int(ROWS - 100))]);
    child.plan_mut().unwrap().all_param = [0].into_iter().collect();
    let inner = Gather { rescan_param: 0, ..gather(child) };
    let list = vec![var(INNER, 1)];
    let tree = NestLoop {
        join: join(outer, inner.into(), JoinType::JoinInner, list),
        ..Default::default()
    };
    let wanted: Vec<_> = (ROWS - 99..=ROWS).flat_map(|n| [n; 3]).collect();
    let stmt = parallel(&tables, tree, 1);
    assert_eq!(sorted(&mut kit, stmt.clone()), wanted);
    assert_eq!((crew.launches(), crew.failed()), (3, 0));
    assert_eq!(launches(&mut kit, stmt), (9, 9));
}

#[test]
fn a_worker_that_is_not_there_is_an_error() {
    struct Nobody;
    impl Team for Nobody {
        fn size(&self) -> usize {
            1
        }
        fn start(&mut self, _: &mut Session, _: Vec<Vec<u8>>) -> SqlResult<()> {
            Ok(())
        }
        fn receive(&mut self, _: &mut Session, _: bool) -> SqlResult<Arrival> {
            Ok(Arrival::Gone(0))
        }
        fn grant(&mut self, _: &mut Session, _: usize, _: u64) -> SqlResult<()> {
            Ok(())
        }
        fn stop(&mut self, _: &mut Session) -> SqlResult<()> {
            Ok(())
        }
    }
    let (mut kit, _, tables) = ready(3);
    *kit.session.slot::<Carrier>() = Carrier(Some(|_, _| Ok(Some(Box::new(Nobody)))));
    let error = rows(&mut kit, parallel(&tables, gather(part(vec![])), 0)).unwrap_err();
    assert_eq!(error.message, "lost connection to parallel worker");
}
