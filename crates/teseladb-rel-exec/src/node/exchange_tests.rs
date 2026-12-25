//! Workers that send each other the rows of a join.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::bless;
use teseladb_rel_core::{Attribute, Oid, PgFn, SqlError, TupleDesc};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{
    Exchange, FieldSelect, Gather, HashJoin, JoinType, Limit, Node, Plan, PlannedStmt, RowExpr, Var,
};
use teseladb_rel_testkit::Kit;

use super::crew::Crew;
use super::gather_tests::{ROWS, gather, numbers, parallel, part, ready, with};
use super::sort_tests::{INNER, OUTER, big, hash_join, over, read, statement};
use super::tests::{EQ, GT, LT, int, op, rows, targets, var};
use crate::instrument::tests::measured;

/// The rows of a plan, each sent to the worker of its column `key`.
fn sent(id: i32, child: Node, key: i16, isinner: bool) -> Node {
    let columns = child.plan().unwrap().targetlist.len() as i16;
    let mut plan = over(child);
    plan.targetlist = targets((1..=columns).map(|n| var(OUTER, n)).collect());
    plan.plan_node_id = id;
    Exchange {
        plan,
        hashkeys: vec![var(OUTER, key)],
        hashoperators: vec![Node::OidItem(Oid(EQ))],
        hashcollations: vec![Node::OidItem(Oid::INVALID)],
        isinner,
    }
    .into()
}

/// A join of `outer.column = inner.column` with the two sides sent, or not.
fn joined(
    ids: Option<[i32; 2]>,
    (outer, left): (Node, i16),
    (inner, right): (Node, i16),
    kind: JoinType,
    list: Vec<Node>,
) -> HashJoin {
    match ids {
        Some([a, b]) => hash_join(
            (sent(a, outer, left, false), left),
            (sent(b, inner, right, true), right),
            kind,
            list,
        ),
        None => hash_join((outer, left), (inner, right), kind, list),
    }
}

/// Enough columns for the frames to fill the room between two workers.
fn wide(mut list: Vec<Node>) -> Vec<Node> {
    list.extend((0..30).map(|_| var(OUTER, 1)));
    list
}

fn all(kit: &mut Kit, stmt: PlannedStmt) -> Vec<Vec<Option<i32>>> {
    let mut all = rows(kit, stmt).unwrap();
    all.sort_unstable();
    all
}

#[test]
fn the_pairs_of_a_join_meet_in_one_worker() {
    use JoinType::{JoinAnti, JoinFull, JoinInner, JoinLeft, JoinRight, JoinSemi};
    for free in [3, 2, 1, 0] {
        for kind in [JoinInner, JoinLeft, JoinRight, JoinFull, JoinSemi, JoinAnti] {
            let (mut kit, crew, tables) = ready(free);
            let tables = [tables[0]; 2];
            let list = || match kind {
                JoinSemi | JoinAnti => vec![var(OUTER, 1)],
                _ => vec![var(OUTER, 1), var(INNER, 1), var(INNER, 2)],
            };
            let quals = |table: i32| {
                let limit = if table == 1 { (GT, 3000) } else { (LT, 9000) };
                vec![op(limit.0, var(table, 1), int(limit.1))]
            };
            let one = joined(None, (read(1, quals(1)), 1), (read(2, quals(2)), 1), kind, list());
            let wanted = all(&mut kit, statement(&tables, one.into(), 0));
            let mut inner = read(2, quals(2));
            inner.plan_mut().unwrap().parallel_aware = true;
            let ids = Some([5, 6]);
            let tree = joined(ids, (part(quals(1)), 1), (inner, 1), kind, list());
            let stmt = parallel(&tables, gather(tree.into()), 0);
            assert!(all(&mut kit, stmt.clone()) == wanted, "{kind:?} {free}");
            assert_eq!(crew.failed(), 0);
            let report = measured(&mut kit, stmt, crate::instrument::tests::COUNTS);
            assert_eq!(report.nodes[&0].facts.detail, Detail::Launched(free as u64));
        }
    }
}

#[test]
fn a_table_with_one_key_is_parted_once_for_all_the_sessions() {
    for (free, leads, batches) in [(1, "on", 4), (1, "off", 2), (3, "off", 8)] {
        let (mut kit, crew, tables) = ready(free);
        kit.session.guc.set("parallel_leader_participation", leads);
        kit.session.guc.set("work_mem", "64");
        kit.session.guc.set("hash_mem_multiplier", "1");
        let few = part(vec![op(LT, var(1, 1), int(10))]);
        let mut same = read(2, vec![op(EQ, var(2, 2), int(3))]);
        let plan = same.plan_mut().unwrap();
        plan.targetlist = targets((0..32).map(|_| var(2, 2)).collect());
        plan.parallel_aware = true;
        let list = vec![var(OUTER, 1), var(INNER, 1)];
        let mut tree = joined(Some([5, 6]), (few, 2), (same, 1), JoinType::JoinInner, list);
        let hash = tree.join.plan.righttree.as_mut().unwrap();
        hash.plan_mut().unwrap().parallel_aware = true;
        let stmt = parallel(&[tables[0]; 2], gather(tree.into()), 0);
        let report = measured(&mut kit, stmt, crate::instrument::tests::COUNTS);
        assert_eq!(crew.failed(), 0);
        let table = report.nodes.values().find_map(|node| match &node.facts.detail {
            Detail::Hash(table) => Some((table.first_batches, table.batches)),
            _ => None,
        });
        assert_eq!(table, Some((1, batches)), "{free} {leads}");
    }
}

/// `(t join t on b = a and few of the second) join t on a`, whose first join is the outer side of the other.
fn three(split: bool) -> Node {
    let source = |table: u32, quals: Vec<Node>| {
        let mut node = read(table, quals);
        node.plan_mut().unwrap().parallel_aware = split;
        node
    };
    let few = vec![op(LT, var(2, 1), int(6))];
    let list = wide(vec![var(OUTER, 1), var(INNER, 1)]);
    let below = joined(
        split.then_some([5, 6]),
        (source(1, vec![]), 2),
        (source(2, few), 1),
        JoinType::JoinInner,
        list,
    );
    let list = vec![var(OUTER, 1), var(OUTER, 2), var(OUTER, 32), var(INNER, 2)];
    let third = source(3, vec![]);
    joined(split.then_some([7, 8]), (below.into(), 1), (third, 1), JoinType::JoinInner, list).into()
}

#[test]
fn joins_over_joins_do_not_wait_for_each_other() {
    let (mut kit, crew, tables) = ready(3);
    let tables = [tables[0]; 3];
    let wanted = all(&mut kit, statement(&tables, three(false), 0));
    assert_eq!(wanted.len(), (1..=ROWS).filter(|a| (1..6).contains(&(a % 7))).count());
    for _ in 0..5 {
        assert!(all(&mut kit, parallel(&tables, gather(three(true)), 0)) == wanted);
    }
    // The rows that wait go to disk.
    kit.session.guc.set("work_mem", "64");
    assert!(all(&mut kit, parallel(&tables, gather(three(true)), 0)) == wanted);
    assert_eq!(crew.failed(), 0);
}

#[test]
fn the_workers_that_wait_for_others_stop_too() {
    let (mut kit, crew, tables) = ready(3);
    let tables = [tables[0]; 3];
    let plan = over(gather(three(true)).into());
    let tree = Limit { plan, limit_count: Some(big(5)), ..Limit::default() };
    assert_eq!(all(&mut kit, parallel(&tables, tree, 0)).len(), 5);
    assert_eq!(crew.failed(), 0);
}

/// `ROW(…)`.
fn record(args: Vec<Node>) -> Node {
    RowExpr { args, row_typeid: t::RECORDOID, ..RowExpr::default() }.into()
}

/// The column `n` of a side of a join, or of what is under a node, which is a `record`.
fn whole(side: i32, n: i16) -> Node {
    let of = Var { varno: side, varattno: n, vartype: t::RECORDOID, ..Var::default() };
    Var { vartypmod: -1, ..of }.into()
}

/// The column `n` of a `record`.
fn field(of: Node, n: i16) -> Node {
    let one = FieldSelect { arg: Some(of), fieldnum: n, ..FieldSelect::default() };
    FieldSelect { resulttype: t::INT4OID, resulttypmod: -1, ..one }.into()
}

#[test]
fn a_record_that_another_session_made_is_read_as_it_was() {
    let (mut kit, crew, tables) = ready(3);
    kit.session.guc.set("parallel_leader_participation", "off");
    // The numbers of the leader are for other types.
    for (n, of) in (1..).zip([t::TEXTOID, t::BOOLOID, t::INT8OID]) {
        let columns = vec![Attribute::new("c", of, -1, Oid::INVALID); n];
        bless(&mut kit.session, &TupleDesc::new(columns));
    }
    let side = |table: i32| {
        let mut side = read(table as u32, vec![op(LT, var(table, 1), int(5000))]);
        // Each worker makes two types, and in another order for each side.
        let rows = [
            record(vec![var(table, 1), var(table, 2)]),
            record(vec![var(table, 2), var(table, 1), int(table)]),
        ];
        let [a, b] = if table == 1 { rows } else { rows.map(|r| record(vec![r, int(9)])) };
        let plan = side.plan_mut().unwrap();
        (plan.targetlist, plan.parallel_aware) = (targets(vec![var(table, 1), a, b]), true);
        side
    };
    let send = |id, child: Node, isinner| {
        let mut node = sent(id, child, 1, isinner);
        let list = vec![var(OUTER, 1), whole(OUTER, 2), whole(OUTER, 3)];
        node.plan_mut().unwrap().targetlist = targets(list);
        node
    };
    let list = vec![
        whole(OUTER, 2),
        whole(INNER, 3),
        field(whole(OUTER, 3), 3),
        field(field_of_record(whole(INNER, 2)), 2),
    ];
    let sides = [send(5, side(1), false), send(6, side(2), true)];
    let [left, right] = sides;
    let mut tree = hash_join((left, 1), (right, 1), JoinType::JoinInner, list);
    let table = tree.join.plan.righttree.as_mut().unwrap().plan_mut().unwrap();
    table.targetlist = targets(vec![var(OUTER, 1), whole(OUTER, 2), whole(OUTER, 3)]);
    let list = vec![
        field(whole(OUTER, 1), 1),
        field(field_of_record(whole(OUTER, 2)), 3),
        var(OUTER, 3),
        var(OUTER, 4),
    ];
    let gather = Gather {
        plan: Plan { targetlist: targets(list), ..over(tree.into()) },
        num_workers: 3,
        rescan_param: -1,
        ..Gather::default()
    };
    let stmt = parallel(&[tables[0]; 2], gather, 0);
    for _ in 0..2 {
        let got = all(&mut kit, stmt.clone());
        assert_eq!(crew.failed(), 0);
        assert!(got == (1..5000).map(|a| [a, 2, 1, a % 7].map(Some).to_vec()).collect::<Vec<_>>());
    }
}

/// The first column of a `record`, which is another one.
fn field_of_record(of: Node) -> Node {
    let one = FieldSelect { arg: Some(of), fieldnum: 1, ..FieldSelect::default() };
    FieldSelect { resulttype: t::RECORDOID, resulttypmod: -1, ..one }.into()
}

#[test]
fn an_error_of_a_worker_does_not_leave_the_others_waiting() {
    const BROKEN: (&str, PgFn) = ("int4lt", |_, call| match call.arg_i32(0)? {
        7_003 => Err(SqlError::internal("it is broken")),
        n => Ok(Some((n < call.arg_i32(1)?).into())),
    });
    let (mut kit, _, tables) = ready(3);
    Crew::hire(&mut kit, || with(&[BROKEN]).0, 3);
    let error = rows(&mut kit, parallel(&[tables[0]; 3], gather(three(true)), 0)).unwrap_err();
    assert_eq!(error.message, "it is broken");
    Crew::hire(&mut kit, numbers, 3);
    assert!(rows(&mut kit, parallel(&[tables[0]; 3], gather(three(true)), 0)).is_ok());
}
