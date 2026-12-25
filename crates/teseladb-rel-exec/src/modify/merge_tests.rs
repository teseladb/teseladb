//! `MERGE`, partitions, rows from outside and privileges. The values and the errors are those the reference gives for the same
//! statements over the same tables.

use std::rc::Rc;

use teseladb_rel_catalog::lock::ROW_EXCLUSIVE;
use teseladb_rel_core::functions::F_BTINT4CMP;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Row, SqlResult, states};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::partition::PARTITION_STRATEGY_LIST;
use teseladb_rel_nodes::{
    ACL_INSERT, ACL_SELECT, Append, CmdType, Join, JoinType, MergeAction, MergeMatchKind,
    MergeSupportFunc, ModifyTable, NestLoop, Node, PartitionBoundSpec, PartitionPruneInfo,
    PartitionPruneStepOp, PartitionedRelPruneInfo, Plan, PlannedStmt, RTEPermissionInfo,
    RangeTblEntry, Scan, SeqScan, Sort, TargetEntry, ValuesScan, Var,
};
use teseladb_rel_testkit::{Kit, TableLocks};

use super::race_tests::{Away, MovedOff, raced, unseen};
use super::tests::{INNER, Values, equal, functions, given, insert, new, old, row, run, statement};
use crate::instrument::tests::{COUNTS, counts, measured};
use crate::node::tests::{LT, PLUS, int, op, plan, targets, var};

const OUTER: i32 = -2;

/// `p (a, b)` by the values of `a`: 1, 2 and 3 go to `p1 (a, b)`, and 11 and 12 to `p2 (b, a)`.
pub(super) fn partitions(kit: &mut Kit) -> [Oid; 3] {
    let int4 = t::INT4OID;
    let p = kit.partitioned("p", &[("a", int4), ("b", int4)], PARTITION_STRATEGY_LIST, &[1]);
    let of = |values: &[i32]| PartitionBoundSpec {
        strategy: PARTITION_STRATEGY_LIST,
        listdatums: values.iter().map(|v| int(*v)).collect(),
        ..PartitionBoundSpec::default()
    };
    let p1 = kit.partition(p, "p1", &[("a", int4), ("b", int4)], of(&[1, 2, 3]));
    let p2 = kit.partition(p, "p2", &[("b", int4), ("a", int4)], of(&[11, 12]));
    [p, p1, p2]
}

/// The statement over `p`, with its partitions as the tables 3 and 4.
pub(super) fn over(tables: [Oid; 3], tree: ModifyTable) -> PlannedStmt {
    let mut stmt = statement(tables[0], tree.operation, tree);
    for relid in &tables[1..] {
        stmt.rtable
            .push(RangeTblEntry { relid: *relid, relkind: b'r', ..Default::default() }.into());
    }
    stmt
}

/// `insert into p values … returning a, b`
pub(super) fn add(rows: &[(i32, i32)]) -> ModifyTable {
    let rows: Vec<_> = rows.iter().map(|(a, b)| (*a, Some(*b))).collect();
    let mut node = insert(&rows, vec![var(1, 1), var(1, 2)]);
    if let Some(Node::ValuesScan(scan)) = &mut node.plan.lefttree {
        scan.scan.plan.targetlist.pop();
    }
    node
}

fn rows_of(kit: &mut Kit, table: Oid) -> Vec<Values> {
    let scan = Scan { plan: plan(vec![var(1, 1), var(1, 2)]), scanrelid: 1 };
    run(kit, statement(table, CmdType::CmdSelect, SeqScan { scan })).unwrap().0
}

#[test]
fn a_row_goes_to_its_partition() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    let done = run(&mut kit, over(tables, add(&[(1, 10), (11, 20)])));
    assert_eq!(done, Ok((vec![row([1, 10]), row([11, 20])], 2)));
    assert_eq!(rows_of(&mut kit, tables[1]), [row([1, 10])]);
    assert_eq!(rows_of(&mut kit, tables[2]), [row([20, 11])]);

    let error = run(&mut kit, over(tables, add(&[(30, 1)]))).unwrap_err();
    assert_eq!(error.code, states::CHECK_VIOLATION);
    assert_eq!(error.message, "no partition of relation \"p\" found for row");
    let detail = "Partition key of the failing row contains (a) = (30).";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));

    let error = run(&mut kit, statement(tables[1], CmdType::CmdInsert, add(&[(12, 5)])));
    let error = error.unwrap_err();
    assert_eq!(error.message, "new row for relation \"p1\" violates partition constraint");
    assert_eq!(error.fields.detail.as_deref(), Some("Failing row contains (12, 5)."));
}

/// `update p set a = … returning old.a, new.a, b`
pub(super) fn change(tables: [Oid; 3], to: impl Fn(Node) -> Node) -> PlannedStmt {
    let entry = |expr: Node, resno, name: &str| -> Node {
        let resname = Some(name.to_owned());
        TargetEntry { expr: Some(expr), resno, resname, resjunk: true, ..Default::default() }.into()
    };
    let system = |varno: i32, varattno, vartype| -> Node {
        Var { varno, varattno, vartype, vartypmod: -1, ..Var::default() }.into()
    };
    let scan = |rti: i32, a| -> Node {
        let mut targetlist = targets(vec![to(var(rti, a))]);
        targetlist.push(entry(system(rti, -1, t::TIDOID), 2, "ctid"));
        targetlist.push(entry(system(rti, -6, t::OIDOID), 3, "tableoid"));
        let plan = Plan { targetlist, ..Plan::default() };
        SeqScan { scan: Scan { plan, scanrelid: rti as u32 } }.into()
    };
    let mut list = targets(vec![var(OUTER, 1)]);
    list.push(entry(system(OUTER, 2, t::TIDOID), 2, "ctid"));
    list.push(entry(system(OUTER, 3, t::OIDOID), 3, "tableoid"));
    let below = Append {
        plan: Plan { targetlist: list, ..Plan::default() },
        appendplans: vec![scan(3, 1), scan(4, 2)],
        first_partial_plan: 2,
        part_prune_index: -1,
        ..Append::default()
    };
    // All the rows are read before the first one changes.
    let below = Sort {
        plan: Plan {
            targetlist: below.plan.targetlist.clone(),
            lefttree: Some(below.into()),
            ..Plan::default()
        },
        num_cols: 1,
        sort_col_idx: vec![1],
        sort_operators: vec![Oid(LT)],
        collations: vec![Oid::INVALID],
        nulls_first: vec![false],
    };
    let returned = |rti: i32, a, b| {
        let of = |node: Node| match node {
            Node::Var(var) => Node::from(Var { varno: rti, ..*var }),
            node => node,
        };
        Node::List(targets(vec![of(old(a)), of(new(a)), var(rti, b)]))
    };
    let numbers = |list: &[i32]| list.iter().map(|n| Node::IntItem(*n)).collect::<Vec<_>>();
    let node = ModifyTable {
        plan: Plan {
            targetlist: targets(vec![var(1, 1), var(1, 1), var(1, 2)]),
            lefttree: Some(below.into()),
            ..Plan::default()
        },
        operation: CmdType::CmdUpdate,
        can_set_tag: true,
        root_relation: 1,
        result_relations: numbers(&[3, 4]),
        update_colnos_lists: vec![Node::List(numbers(&[1])), Node::List(numbers(&[2]))],
        returning_lists: vec![returned(3, 1, 2), returned(4, 2, 1)],
        ..ModifyTable::default()
    };
    let mut stmt = over(tables, node);
    stmt.perm_infos =
        vec![RTEPermissionInfo { updated_cols: given(&[1]), ..Default::default() }.into()];
    stmt
}

#[test]
fn an_update_can_move_a_row_to_another_partition() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    run(&mut kit, over(tables, add(&[(1, 10), (2, 20)]))).unwrap();
    let done = run(&mut kit, change(tables, |a| op(PLUS, a, int(10))));
    assert_eq!(done, Ok((vec![row([1, 11, 10]), row([2, 12, 20])], 2)));
    assert_eq!(rows_of(&mut kit, tables[1]), [] as [Values; 0]);
    assert_eq!(rows_of(&mut kit, tables[2]), [row([10, 11]), row([20, 12])]);

    // A row that stays is changed in its place.
    let done = run(&mut kit, change(tables, |_| int(12)));
    assert_eq!(done, Ok((vec![row([11, 12, 10]), row([12, 12, 20])], 2)));
    let error = run(&mut kit, change(tables, |_| int(50))).unwrap_err();
    assert_eq!(error.message, "no partition of relation \"p\" found for row");
}

/// A `WHEN` of a `MERGE`.
pub(super) fn when(kind: MergeMatchKind, command_type: CmdType, list: Vec<Node>) -> MergeAction {
    let update_colnos = match command_type {
        CmdType::CmdUpdate => vec![Node::IntItem(2)],
        _ => Vec::new(),
    };
    let target_list = targets(list);
    MergeAction { match_kind: kind, command_type, target_list, update_colnos, ..Default::default() }
}

/// `merge into t using (values …) s (id, d) on t.id = s.id … returning merge_action(), …`. With `whole` the rows of `t`
/// without a match are read too.
pub(super) fn merge(
    source: &[(i32, i32)],
    whole: bool,
    actions: Vec<MergeAction>,
    list: Vec<Node>,
) -> Node {
    let values = source.iter().map(|(id, d)| Node::List(vec![int(*id), int(*d)])).collect();
    let scan = Scan { plan: plan(vec![var(2, 1), var(2, 2)]), scanrelid: 2 };
    let source = ValuesScan { scan, values_lists: values }.into();
    let target = super::tests::places(vec![var(1, 1)], None, "ctid");
    // The target is on the outer side only when all its rows are read.
    let (s, t_, lefttree, righttree) =
        if whole { (INNER, OUTER, target, source) } else { (OUTER, INNER, source, target) };
    let mut targetlist = targets(vec![var(s, 1), var(s, 2)]);
    let (varno, vartype) = (t_, t::TIDOID);
    let ctid = Var { varno, varattno: 2, vartype, vartypmod: -1, ..Var::default() };
    let (expr, resname) = (Some(ctid.into()), Some("ctid".to_owned()));
    targetlist
        .push(TargetEntry { expr, resno: 3, resname, resjunk: true, ..Default::default() }.into());
    let (lefttree, righttree) = (Some(lefttree), Some(righttree));
    let join = Join {
        plan: Plan { targetlist, lefttree, righttree, ..Plan::default() },
        jointype: JoinType::JoinLeft,
        joinqual: vec![equal(var(OUTER, 1), var(INNER, 1))],
        ..Join::default()
    };
    let below = NestLoop { join, nest_params: Vec::new() };
    let action = MergeSupportFunc { msftype: t::TEXTOID, ..MergeSupportFunc::default() };
    let list = targets(std::iter::once(action.into()).chain(list).collect());
    let condition = if whole { vec![equal(var(1, 1), var(INNER, 1))] } else { Vec::new() };
    ModifyTable {
        plan: Plan { targetlist: list.clone(), lefttree: Some(below.into()), ..Plan::default() },
        operation: CmdType::CmdMerge,
        can_set_tag: true,
        result_relations: vec![Node::IntItem(1)],
        returning_lists: vec![Node::List(list)],
        merge_action_lists: vec![Node::List(actions.into_iter().map(Node::from).collect())],
        merge_join_conditions: vec![Node::List(condition)],
        ..ModifyTable::default()
    }
    .into()
}

type Merged = (Vec<(String, Values)>, u64);

pub(super) fn merged(kit: &mut Kit, table: Oid, tree: Node) -> SqlResult<Merged> {
    let stmt = statement(table, CmdType::CmdMerge, tree);
    let s = &mut kit.session;
    let mut running = crate::execute(s, Rc::new(stmt), Rc::new([]))?;
    let mut dest = teseladb_rel_nodes::pipeline::Collect::default();
    let count = running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    let number = |v: &Option<Datum>| v.as_ref().map(|v| v.as_i32().unwrap());
    let of = |r: &Row| {
        let action = r.0[0].as_ref().unwrap().as_str().unwrap().to_owned();
        (action, r.0[1..].iter().map(number).collect())
    };
    Ok((dest.rows.iter().map(of).collect(), count))
}

/// `t (id primary key, n)` with (1, 10), (2, 20) and (3, 30).
fn target(mut kit: Kit) -> (Kit, Oid) {
    let table = kit.table("t", &[("id", t::INT4OID), ("n", t::INT4OID)], &["id"]);
    let rows = [(1, 10), (2, 20), (3, 30)];
    kit.rows(table, rows.map(|(id, n)| vec![Some(id.into()), Some(n.into())]).to_vec());
    (kit, table)
}

fn actions() -> Vec<MergeAction> {
    let deletes = MergeAction {
        qual: Some(Node::List(vec![equal(var(INNER, 2), int(0))])),
        ..when(MergeMatchKind::MergeWhenMatched, CmdType::CmdDelete, vec![])
    };
    let sum = vec![op(PLUS, var(1, 2), var(INNER, 2))];
    let both = vec![var(INNER, 1), var(INNER, 2)];
    vec![
        deletes,
        when(MergeMatchKind::MergeWhenMatched, CmdType::CmdUpdate, sum),
        when(MergeMatchKind::MergeWhenNotMatchedByTarget, CmdType::CmdInsert, both),
    ]
}

#[test]
fn a_merge_changes_removes_and_adds_rows() {
    let (mut kit, table) = target(Kit::new(&functions()));
    let list = vec![old(2), new(2), var(OUTER, 1)];
    let tree = merge(&[(1, 5), (2, 0), (9, 9)], false, actions(), list);
    let wanted = vec![
        ("UPDATE".to_owned(), vec![Some(10), Some(15), Some(1)]),
        ("DELETE".to_owned(), vec![Some(20), None, Some(2)]),
        ("INSERT".to_owned(), vec![None, Some(9), Some(9)]),
    ];
    assert_eq!(merged(&mut kit, table, tree), Ok((wanted, 3)));

    let (mut kit, table) = target(super::race_tests::blind());
    let set = when(MergeMatchKind::MergeWhenMatched, CmdType::CmdUpdate, vec![var(INNER, 2)]);
    let error = merged(&mut kit, table, merge(&[(1, 5), (1, 6)], false, vec![set], vec![]));
    let error = error.unwrap_err();
    assert_eq!(error.code, states::CARDINALITY_VIOLATION);
    assert_eq!(error.message, "MERGE command cannot affect row a second time");
}

#[test]
fn a_merge_sees_the_rows_the_source_does_not_have() {
    let (mut kit, table) = target(Kit::new(&functions()));
    let actions = vec![
        when(MergeMatchKind::MergeWhenMatched, CmdType::CmdNothing, vec![]),
        when(MergeMatchKind::MergeWhenNotMatchedBySource, CmdType::CmdDelete, vec![]),
    ];
    let tree = merge(&[(1, 5)], true, actions, vec![var(1, 1), var(1, 2)]);
    let gone = |id, n| ("DELETE".to_owned(), row([id, n]));
    assert_eq!(merged(&mut kit, table, tree), Ok((vec![gone(2, 20), gone(3, 30)], 2)));
    assert_eq!(rows_of(&mut kit, table), [row([1, 10])]);
}

#[test]
fn rows_from_outside_go_to_their_partition() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    let s = &mut kit.session;
    let rel = s.relation(tables[0]).unwrap();
    let mut sink = crate::insert(s, &rel).unwrap();
    let of = |a: i32, b: i32| Row(vec![Some(a.into()), Some(b.into())]);
    assert_eq!(sink.row(s, &of(1, 10)), Ok(true));
    assert_eq!(sink.row(s, &of(11, 20)), Ok(true));
    let error = sink.row(s, &of(30, 1)).unwrap_err();
    assert_eq!(error.code, states::CHECK_VIOLATION);
    sink.finish(s).unwrap();
    assert_eq!(rows_of(&mut kit, tables[1]), [row([1, 10])]);
    assert_eq!(rows_of(&mut kit, tables[2]), [row([20, 11])]);
}

#[test]
fn a_statement_needs_the_rights_it_asks_for() {
    let mut all = functions();
    // Nobody can do anything with a table, and `SELECT` is granted on its first column.
    all.push(("has_table_privilege_id_id", |_, _| Ok(Some(false.into()))));
    all.push(("has_any_column_privilege_id_id", |_, _| Ok(Some(false.into()))));
    all.push(("has_column_privilege_id_id_attnum", |_, call| {
        let column = call.arg(2)?.as_i16()?;
        Ok(Some((column == 1 && call.arg(3)?.as_str()? == "SELECT").into()))
    }));
    let (mut kit, relid) = target(Kit::new(&all));
    let s = &mut kit.session;
    s.user = Oid(77);
    let mut ask = |required_perms, selected: &[usize]| {
        let selected_cols = given(selected);
        let info = RTEPermissionInfo { relid, required_perms, selected_cols, ..Default::default() };
        crate::check_permissions(s, &info)
    };
    assert_eq!(ask(ACL_SELECT, &[1]), Ok(()));
    for (rights, columns) in
        [(ACL_SELECT, &[1, 2][..]), (ACL_SELECT, &[]), (ACL_INSERT | ACL_SELECT, &[1])]
    {
        let error = ask(rights, columns).unwrap_err();
        assert_eq!(error.code, states::INSUFFICIENT_PRIVILEGE);
        assert_eq!(error.message, "permission denied for table t");
    }
}

#[test]
fn a_transaction_that_only_reads_changes_nothing() {
    let (mut kit, m) = target(Kit::new(&functions()));
    let s = &mut kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, true, false).unwrap();
    let mut stmt = statement(m, CmdType::CmdInsert, insert(&[(4, Some(1))], vec![]));
    let info = RTEPermissionInfo { relid: m, required_perms: ACL_INSERT, ..Default::default() };
    stmt.perm_infos = vec![info.into()];
    let error = run(&mut kit, stmt).unwrap_err();
    assert_eq!(error.code, states::READ_ONLY_SQL_TRANSACTION);
    assert_eq!(error.message, "cannot execute INSERT in a read-only transaction");
}

#[test]
fn how_many_rows_a_merge_adds_changes_and_deletes() {
    let (mut kit, table) = target(Kit::new(&functions()));
    let tree = merge(&[(1, 1), (3, 0), (9, 9), (8, 8)], false, actions(), vec![]);
    let stmt = statement(table, CmdType::CmdMerge, tree);
    let report = measured(&mut kit, stmt, COUNTS);
    let node = &report.nodes[&0];
    assert_eq!((counts(node), &node.facts.detail), ((4, 1), &Detail::Merge(2, 1, 1)));
    assert_eq!(counts(&report.nodes[&1]), (4, 1));
}

#[test]
fn a_match_that_another_transaction_undoes_counts_as_two_rows() {
    let (mut kit, table) = target(raced(Some(Row(vec![Some(7.into()), Some(70.into())]))));
    let mut actions = actions();
    actions.push(when(MergeMatchKind::MergeWhenNotMatchedBySource, CmdType::CmdNothing, vec![]));
    let stmt = statement(table, CmdType::CmdMerge, merge(&[(1, 5)], true, actions, vec![]));
    let report = measured(&mut kit, stmt, COUNTS);
    // The three rows of the target, and the one of the source that has none any more.
    assert_eq!(counts(&report.nodes[&1]), (4, 1));
    assert_eq!(report.nodes[&0].facts.detail, Detail::Merge(1, 0, 0));
}

#[test]
fn a_partition_left_out_at_the_start_is_not_written() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    run(&mut kit, over(tables, add(&[(1, 10), (11, 20)]))).unwrap();
    let mut stmt = change(tables, |a| op(PLUS, a, int(1)));
    let step = PartitionPruneStepOp {
        opstrategy: 3,
        exprs: vec![op(PLUS, int(5), int(6))],
        cmpfns: vec![Node::OidItem(F_BTINT4CMP)],
        ..Default::default()
    };
    let level = PartitionedRelPruneInfo {
        rtindex: 1,
        present_parts: [0, 1].into_iter().collect(),
        nparts: 2,
        subplan_map: vec![0, 1],
        subpart_map: vec![-1, -1],
        leafpart_rti_map: vec![3, 4],
        relid_map: tables[1..].to_vec(),
        initial_pruning_steps: vec![step.into()],
        ..Default::default()
    };
    let prune_infos = vec![Node::List(vec![level.into()])];
    stmt.part_prune_infos = vec![PartitionPruneInfo { prune_infos, ..Default::default() }.into()];
    let Some(Node::ModifyTable(node)) = &mut stmt.plan_tree else { panic!("no node") };
    let sort = node.plan.lefttree.as_mut().and_then(Node::plan_mut).unwrap();
    let Some(Node::Append(below)) = &mut sort.lefttree else { panic!("no plans") };
    below.part_prune_index = 0;
    let mut all_out = stmt.clone();
    let report = measured(&mut kit, stmt, COUNTS);
    let kept: Vec<_> = [0, 2].iter().map(|id| report.nodes[id].facts.kept.clone()).collect();
    assert_eq!(kept, [Some(vec![1]), Some(vec![1])]);
    // The plan of the other partition is not in the report.
    assert!(!report.nodes.contains_key(&3) && report.nodes.contains_key(&4));
    assert_eq!(rows_of(&mut kit, tables[1]), [row([1, 10])]);
    assert_eq!(rows_of(&mut kit, tables[2]), [row([20, 12])]);
    // It says when none was left, though it keeps the first one.
    let Some(Node::PartitionPruneInfo(info)) = all_out.part_prune_infos.first_mut() else {
        panic!("no steps")
    };
    let Some(Node::List(levels)) = info.prune_infos.first_mut() else { panic!("no levels") };
    let Some(Node::PartitionedRelPruneInfo(level)) = levels.first_mut() else { panic!("no level") };
    let Some(Node::PartitionPruneStepOp(step)) = level.initial_pruning_steps.first_mut() else {
        panic!("no step")
    };
    step.exprs = vec![op(PLUS, int(500), int(6))];
    let report = measured(&mut kit, all_out, COUNTS);
    assert_eq!(report.nodes[&0].facts.kept, Some(Vec::new()));
}

#[test]
fn a_row_that_goes_to_another_partition_leaves_word_of_it() {
    let mut kit = Kit::with(&functions(), unseen);
    let tables = partitions(&mut kit);
    run(&mut kit, over(tables, add(&[(1, 10)]))).unwrap();
    run(&mut kit, change(tables, |a| op(PLUS, a, int(1)))).unwrap();
    assert_eq!(kit.session.slot::<MovedOff>().0, 0);
    run(&mut kit, change(tables, |a| op(PLUS, a, int(9)))).unwrap();
    assert_eq!(kit.session.slot::<MovedOff>().0, 1);
}

#[test]
fn a_merge_does_not_follow_a_row_to_another_partition() {
    let (mut kit, table) = target(raced(None));
    kit.session.slot::<Away>().0 = true;
    let stmt = statement(table, CmdType::CmdMerge, merge(&[(1, 5)], false, actions(), vec![]));
    let error = run(&mut kit, stmt).unwrap_err();
    let text = "tuple to be locked was already moved to another partition due to concurrent update";
    assert_eq!((error.code, &*error.message), (states::T_R_SERIALIZATION_FAILURE, text));
}

#[test]
fn a_partition_is_locked_before_it_takes_rows() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    let locks = |kit: &mut Kit| std::mem::take(&mut kit.session.slot::<TableLocks>().held);
    locks(&mut kit);
    run(&mut kit, over(tables, add(&[(1, 10), (2, 20)]))).unwrap();
    assert_eq!(locks(&mut kit), [(tables[1], ROW_EXCLUSIVE)]);
    // The table of the plan is locked by who makes it.
    let mut stmt = change(tables, |a| op(PLUS, a, int(10)));
    let Some(Node::ModifyTable(node)) = &mut stmt.plan_tree else { unreachable!() };
    node.result_relations.truncate(1);
    node.update_colnos_lists.truncate(1);
    node.returning_lists.truncate(1);
    let Some(Node::Sort(sort)) = &mut node.plan.lefttree else { unreachable!() };
    let Some(Node::Append(append)) = &mut sort.plan.lefttree else { unreachable!() };
    append.appendplans.truncate(1);
    run(&mut kit, stmt).unwrap();
    assert_eq!(locks(&mut kit), [(tables[2], ROW_EXCLUSIVE)]);
    let s = &mut kit.session;
    let table = s.relation(tables[0]).unwrap();
    let mut sink = super::sink::insert(s, &table).unwrap();
    sink.row(s, &Row(vec![Some(3.into()), Some(5.into())])).unwrap();
    sink.finish(s).unwrap();
    assert_eq!(locks(&mut kit), [(tables[1], ROW_EXCLUSIVE)]);
}
