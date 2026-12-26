//! The numbers of plans made by hand. The expected ones are those the reference gave.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Oid, Row, SqlResult, functions as f};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::instrument::{Detail, Measure, NodeReport, Report, SortMethod};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    FuncExpr, Hash, HashJoin, Join, JoinType, Limit, Material, Memoize, NestLoop, NestLoopParam,
    Node, NullTest, NullTestType, PlannedStmt, SubLinkType, SubPlan, Var,
};
use teseladb_rel_testkit::Kit;

use crate::execute;
use crate::node::sort_tests::{INNER, OUTER, over, read, some, sort, statement, table};
use crate::node::tests::{
    EQ, FUNCTIONS, LT, PLUS, int, op, param, plan, result, sublink, targets, var,
};

/// Numbers the nodes of a plan from its top, the outer side first.
fn number(node: &mut Node, next: &mut i32) {
    let Some(plan) = node.plan_mut() else { return };
    plan.plan_node_id = *next;
    *next += 1;
    for child in [&mut plan.lefttree, &mut plan.righttree].into_iter().flatten() {
        number(child, next);
    }
    let plans = match node {
        Node::BitmapAnd(n) => &mut n.bitmapplans,
        Node::BitmapOr(n) => &mut n.bitmapplans,
        Node::Append(n) => &mut n.appendplans,
        Node::CustomScan(n) => &mut n.custom_plans,
        _ => return,
    };
    plans.iter_mut().for_each(|plan| number(plan, next));
}

pub(crate) const COUNTS: Measure = Measure { on: true, time: false, usage: false };

/// What is known of a statement that is only shown, with the nodes numbered from 0.
pub(crate) fn shown(kit: &mut Kit, mut stmt: PlannedStmt, purpose: Purpose) -> SqlResult<Report> {
    let mut next = 0;
    let plans = stmt.plan_tree.iter_mut().chain(&mut stmt.subplans);
    plans.for_each(|plan| number(plan, &mut next));
    let s = &mut kit.session;
    *s.slot::<Purpose>() = purpose;
    let running = execute(s, Rc::new(stmt), Rc::new([]))?;
    assert_eq!(*s.slot::<Purpose>(), Purpose::Run);
    Ok(running.report())
}

/// Runs a statement and gives what it did, with the nodes numbered from 0.
pub(crate) fn measured(kit: &mut Kit, mut stmt: PlannedStmt, measure: Measure) -> Report {
    let mut next = 0;
    number(stmt.plan_tree.as_mut().unwrap(), &mut next);
    let s = &mut kit.session;
    *s.slot::<Measure>() = measure;
    let mut running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    assert_eq!(*s.slot::<Measure>(), Measure::default());
    running.run(s, true, 0, &mut Collect::default()).unwrap();
    running.finish(s).unwrap();
    running.report()
}

/// The rows and the turns of a node.
pub(crate) fn counts(node: &NodeReport) -> (u64, u64) {
    (node.rows, node.loops)
}

/// `xt (a, b)` with 1 to 10 and the remainder by 3, and `xs (a, b)`.
fn tables(kit: &mut Kit) -> [Oid; 2] {
    let ten: Vec<_> = (1..=10).map(|a| [a, a % 3]).collect();
    [table(kit, "xt", &some(&ten)), table(kit, "xs", &some(&[[1, 1], [2, 2], [2, 3], [5, 4]]))]
}

fn join(outer: Node, inner: Node, jointype: JoinType) -> Join {
    let mut plan = plan(vec![var(OUTER, 1), var(INNER, 2)]);
    (plan.lefttree, plan.righttree) = (Some(outer), Some(inner));
    Join { plan, jointype, ..Join::default() }
}

#[test]
fn a_plan_that_is_not_measured_has_no_numbers() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let report = measured(&mut kit, statement(&both, read(1, vec![]), 0), Measure::default());
    assert_eq!(counts(&report.nodes[&0]), (0, 0));
}

#[test]
fn the_rows_a_condition_leaves_out() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let tree = read(1, vec![op(EQ, var(1, 2), int(1))]);
    let report = measured(&mut kit, statement(&both, tree, 0), COUNTS);
    let node = &report.nodes[&0];
    assert_eq!((counts(node), node.facts.filtered), ((4, 1), [6, 0]));
}

#[test]
fn the_pairs_a_join_leaves_out() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let mut left = join(read(1, vec![]), read(2, vec![]), JoinType::JoinLeft);
    left.joinqual = vec![op(EQ, var(OUTER, 1), var(INNER, 1))];
    let (arg, nulltesttype) = (Some(var(INNER, 2)), NullTestType::IsNull);
    left.plan.qual = vec![NullTest { arg, nulltesttype, ..NullTest::default() }.into()];
    let tree = NestLoop { join: left, nest_params: vec![] };
    let report = measured(&mut kit, statement(&both, tree.into(), 0), COUNTS);
    let node = &report.nodes[&0];
    assert_eq!((counts(node), node.facts.filtered), ((7, 1), [36, 4]));
    assert_eq!(counts(&report.nodes[&1]), (10, 1));
    // The inner side runs once for each row of the outer one.
    assert_eq!(counts(&report.nodes[&2]), (40, 10));
}

#[test]
fn how_rows_were_sorted() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let sorted = || Node::from(sort(read(1, vec![]), &[(2, LT), (1, LT)]));
    let count = teseladb_rel_nodes::Const {
        consttype: t::INT8OID,
        constvalue: Some(3i64.into()),
        ..Default::default()
    };
    let first = Limit { plan: over(sorted()), limit_count: Some(count.into()), ..Limit::default() };
    let report = measured(&mut kit, statement(&both, first.into(), 0), COUNTS);
    let rows: Vec<_> = (0..3).map(|id| counts(&report.nodes[&id])).collect();
    assert_eq!(rows, [(3, 1), (3, 1), (10, 1)]);
    let method = |report: &Report, id: i32| match &report.nodes[&id].facts.detail {
        Detail::Sort(sort) => (sort.method, sort.space.on_disk),
        other => panic!("{other:?}"),
    };
    assert_eq!(method(&report, 1), (SortMethod::TopN, false));
    let report = measured(&mut kit, statement(&both, sorted(), 0), COUNTS);
    assert_eq!(method(&report, 0), (SortMethod::Quick, false));

    let many: Vec<_> = (0..20_000).map(|a| [a * 7919 % 20_000, a]).collect();
    let many = table(&mut kit, "many", &some(&many));
    kit.session.guc.set("work_mem", "64");
    let tree = Node::from(sort(read(1, vec![]), &[(1, LT)]));
    let report = measured(&mut kit, statement(&[many], tree, 0), COUNTS);
    assert_eq!(method(&report, 0), (SortMethod::ExternalMerge, true));
}

#[test]
fn the_table_of_a_join_is_of_the_node_that_fills_it() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let hash =
        Hash { plan: over(read(2, vec![])), hashkeys: vec![var(OUTER, 1)], ..Default::default() };
    let tree = HashJoin {
        join: join(read(1, vec![]), hash.into(), JoinType::JoinInner),
        hashclauses: vec![op(EQ, var(OUTER, 1), var(INNER, 1))],
        hashoperators: vec![Node::OidItem(Oid(EQ))],
        hashcollations: vec![Node::OidItem(Oid::INVALID)],
        hashkeys: vec![var(OUTER, 1)],
    };
    let report = measured(&mut kit, statement(&both, tree.into(), 0), COUNTS);
    let rows: Vec<_> = (0..4).map(|id| counts(&report.nodes[&id])).collect();
    assert_eq!(rows, [(4, 1), (10, 1), (4, 1), (4, 1)]);
    let Detail::Hash(hash) = report.nodes[&2].facts.detail.clone() else { panic!("no table") };
    let sizes = (hash.buckets, hash.first_buckets, hash.batches, hash.first_batches);
    assert_eq!(sizes, (1024, 1024, 1, 1));
    // The reference says 9 kB.
    assert_eq!(hash.peak.div_ceil(1024), 9);
}

#[test]
fn what_was_kept_for_some_parameters() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let mut inner = read(1, vec![op(EQ, var(1, 1), param(0, t::INT4OID))]);
    inner.plan_mut().unwrap().all_param = [0].into_iter().collect();
    let kept = Memoize {
        plan: over(inner),
        num_keys: 1,
        hash_operators: vec![Oid(EQ)],
        collations: vec![Oid::INVALID],
        param_exprs: vec![param(0, t::INT4OID)],
        keyparamids: [0].into_iter().collect(),
        ..Memoize::default()
    };
    let given = Var { varno: OUTER, varattno: 1, vartype: t::INT4OID, ..Var::default() };
    let tree = NestLoop {
        join: join(read(2, vec![]), kept.into(), JoinType::JoinInner),
        nest_params: vec![NestLoopParam { paramno: 0, paramval: Some(Box::new(given)) }.into()],
    };
    let report = measured(&mut kit, statement(&both, tree.into(), 1), COUNTS);
    let rows: Vec<_> = (0..4).map(|id| counts(&report.nodes[&id])).collect();
    assert_eq!(rows, [(4, 1), (4, 1), (4, 4), (3, 3)]);
    let Detail::Memoize(kept) = report.nodes[&2].facts.detail.clone() else { panic!("nothing") };
    assert_eq!((kept.hits, kept.misses, kept.evictions, kept.overflows), (1, 3, 0, 0));
    assert_eq!(kept.peak.div_ceil(1024), 1);
}

/// A function that takes a millisecond and reads a block.
fn slow(argument: Node) -> Node {
    let (funcid, funcresulttype) = (f::F_INT4UP, t::INT4OID);
    FuncExpr { funcid, funcresulttype, args: vec![argument], ..FuncExpr::default() }.into()
}

#[test]
fn the_time_and_the_blocks_of_each_turn() {
    let mut functions = FUNCTIONS.to_vec();
    functions.push(("int4up", |s, call| {
        s.env().sleep(1000)?;
        s.slot::<Usage>().shared.hit += 1;
        Ok(Some(call.arg_i32(0)?.into()))
    }));
    let mut kit = Kit::new(&functions);
    let both = tables(&mut kit);
    let mut below = read(2, vec![]);
    below.plan_mut().unwrap().targetlist = targets(vec![slow(var(2, 1)), var(2, 2)]);
    let tree = Material { plan: over(below) };
    let all = Measure { on: true, time: true, usage: true };
    let report = measured(&mut kit, statement(&both, tree.into(), 0), all);
    for id in 0..2 {
        let node = &report.nodes[&id];
        assert_eq!((node.startup, node.total, node.usage.shared.hit), (1000, 4000, 4));
    }
    assert!(matches!(report.nodes[&0].facts.detail, Detail::Storage(space) if space.bytes > 0));
}

#[test]
fn the_numbers_of_the_subqueries() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let mut below = Node::from(result(vec![int(3)], None));
    below.plan_mut().unwrap().plan_node_id = 7;
    let mut tree = read(1, vec![op(LT, var(1, 1), param(0, t::INT4OID))]);
    let set_param = vec![Node::IntItem(0)];
    let init = SubPlan { is_init_plan: true, set_param, ..sublink(SubLinkType::ExprSublink) };
    tree.plan_mut().unwrap().init_plan = vec![init.into()];
    let stmt = PlannedStmt { subplans: vec![below], ..statement(&both, tree, 1) };
    let report = measured(&mut kit, stmt, COUNTS);
    let node = &report.nodes[&0];
    assert_eq!((counts(node), node.facts.filtered), ((2, 1), [8, 0]));
    assert_eq!(counts(&report.nodes[&7]), (1, 1));
}

/// A subquery that reads some parameters, the first of which it is given.
fn correlated(kind: SubLinkType, plan_id: i32, given: i32, arg: Node) -> Node {
    let par_param = vec![Node::IntItem(given)];
    SubPlan { plan_id, par_param, args: vec![arg], ..sublink(kind) }.into()
}

fn below(mut node: Node, id: i32, params: &[usize]) -> Node {
    let plan = node.plan_mut().unwrap();
    plan.plan_node_id = id;
    plan.all_param = params.iter().copied().collect();
    plan.ext_param = plan.all_param.clone();
    node
}

/// The first column of what a statement gives, and how many times the node 7 ran.
fn runs(kit: &mut Kit, mut stmt: PlannedStmt) -> (Vec<Option<i32>>, u64) {
    number(stmt.plan_tree.as_mut().unwrap(), &mut 0);
    let s = &mut kit.session;
    *s.slot::<Measure>() = COUNTS;
    let mut running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest).unwrap();
    running.finish(s).unwrap();
    let first = |row: &Row| row.0[0].as_ref().map(|v| v.as_i32().unwrap());
    (dest.rows.iter().map(first).collect(), running.report().nodes[&7].loops)
}

/// The reference runs it for every row.
#[test]
fn a_subquery_runs_once_for_each_value_it_is_given() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    let mut of = |list: Vec<Node>, kind: SubLinkType| {
        let mut tree = read(1, vec![]);
        let link = correlated(kind, 1, 0, var(1, 2));
        tree.plan_mut().unwrap().targetlist = targets(vec![link]);
        let subplans = vec![below(result(list, None).into(), 7, &[0])];
        runs(&mut kit, PlannedStmt { subplans, ..statement(&both, tree, 1) })
    };
    let next = || op(PLUS, param(0, t::INT4OID), int(1));
    let expected: Vec<_> = (1..=10).map(|a| Some(a % 3 + 1)).collect();
    assert_eq!(of(vec![next()], SubLinkType::ExprSublink), (expected.clone(), 3));
    // One with a function that gives something else each time runs each time.
    let (funcid, funcresulttype) = (f::F_RANDOM_, t::FLOAT8OID);
    let random = FuncExpr { funcid, funcresulttype, ..FuncExpr::default() };
    assert_eq!(of(vec![next(), random.into()], SubLinkType::ExprSublink), (expected, 10));
}

#[test]
fn what_a_subquery_gave_holds_until_what_is_above_changes() {
    let mut kit = Kit::new(FUNCTIONS);
    let both = tables(&mut kit);
    // Whether some `xs.a` and `xt.a` add up to 6.
    let sum = op(PLUS, param(0, t::INT4OID), param(1, t::INT4OID));
    let inner = below(result(vec![sum], None).into(), 7, &[0, 1]);
    let added = correlated(SubLinkType::ExprSublink, 1, 0, var(2, 1));
    let middle = below(read(2, vec![op(EQ, added, int(6))]), 8, &[1]);
    let exists = correlated(SubLinkType::ExistsSublink, 2, 1, var(1, 1));
    let tree = read(1, vec![exists]);
    let stmt = PlannedStmt { subplans: vec![inner, middle], ..statement(&both, tree, 2) };
    // `xs.a` has 1, 2, 2 and 5: the second 2 does not run it again. The rows found end the scan of `xs`.
    assert_eq!(runs(&mut kit, stmt), (vec![Some(1), Some(4), Some(5)], 7 * 3 + 3 + 2 + 1));
}

#[test]
fn what_a_subquery_gave_is_let_go_when_it_does_not_fit() {
    let mut kit = Kit::new(FUNCTIONS);
    let many: Vec<_> = (0..5_000).map(|a| [a, a]).collect();
    let many = table(&mut kit, "many", &some(&many));
    kit.session.guc.set("work_mem", "64");
    let mut tree = read(1, vec![]);
    let link = correlated(SubLinkType::ExprSublink, 1, 0, var(1, 2));
    tree.plan_mut().unwrap().targetlist = targets(vec![link]);
    let next = op(PLUS, param(0, t::INT4OID), int(1));
    let subplans = vec![below(result(vec![next], None).into(), 7, &[0])];
    let stmt = PlannedStmt { subplans, ..statement(&[many], tree, 1) };
    assert_eq!(runs(&mut kit, stmt), ((1..=5_000).map(Some).collect(), 5_000));
}
