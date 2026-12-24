//! Workers that send each other the rows of a join.

use teseladb_rel_core::{Oid, PgFn, SqlError};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Exchange, HashJoin, JoinType, Limit, Node, PlannedStmt};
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
