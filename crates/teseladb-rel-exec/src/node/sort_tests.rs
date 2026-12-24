//! Rows in order, kept, and joined by hash, with plans made by hand. The expected rows are those the reference gave.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{
    Const, Hash, HashJoin, IncrementalSort, Join, JoinType, Limit, Material, Node, Plan,
    PlannedStmt, RangeTblEntry, Scan, SeqScan, Sort,
};
use teseladb_rel_testkit::Kit;

use super::tests::{
    EQ, FUNCTIONS, GT, LT, fetches, int, op, param, plan, rows, select, sublink, var,
};

pub(crate) const OUTER: i32 = teseladb_rel_nodes::OUTER_VAR;
pub(crate) const INNER: i32 = teseladb_rel_nodes::INNER_VAR;

/// Reads the first two columns of the table `number` of the statement.
pub(crate) fn read(number: u32, qual: Vec<Node>) -> Node {
    let list = vec![var(number as i32, 1), var(number as i32, 2)];
    SeqScan { scan: Scan { plan: Plan { qual, ..plan(list) }, scanrelid: number } }.into()
}

/// A plan over another with its first two columns.
pub(crate) fn over(child: Node) -> Plan {
    let all_param = child.plan().unwrap().all_param.clone();
    let list = vec![var(OUTER, 1), var(OUTER, 2)];
    Plan { lefttree: Some(child), all_param, ..plan(list) }
}

/// A table of two columns with some rows.
pub(crate) fn table(kit: &mut Kit, name: &str, list: &[[Option<i32>; 2]]) -> Oid {
    let table = kit.table(name, &[("a", t::INT4OID), ("b", t::INT4OID)], &[]);
    let row = |r: &[Option<i32>; 2]| r.iter().map(|v| v.map(Into::into)).collect();
    kit.rows(table, list.iter().map(row).collect());
    table
}

pub(crate) fn statement(tables: &[Oid], tree: Node, params: usize) -> PlannedStmt {
    let entry = |relid: &Oid| RangeTblEntry { relid: *relid, ..Default::default() }.into();
    let rtable = tables.iter().map(entry).collect();
    PlannedStmt { rtable, ..select(tree, vec![], params) }
}

pub(crate) fn some(list: &[[i32; 2]]) -> Vec<[Option<i32>; 2]> {
    list.iter().map(|r| r.map(Some)).collect()
}

pub(crate) fn sort(child: Node, columns: &[(i16, u32)]) -> Sort {
    Sort {
        plan: over(child),
        num_cols: columns.len() as i32,
        sort_col_idx: columns.iter().map(|c| c.0).collect(),
        sort_operators: columns.iter().map(|c| Oid(c.1)).collect(),
        collations: vec![Oid::INVALID; columns.len()],
        nulls_first: columns.iter().map(|c| c.1 == GT).collect(),
    }
}

fn limit(child: Node, count: Node) -> Limit {
    Limit { plan: over(child), limit_count: Some(count), ..Default::default() }
}

fn first(rows: SqlResult<Vec<Vec<Option<i32>>>>) -> Vec<Option<i32>> {
    rows.unwrap().into_iter().map(|r| r[0]).collect()
}

pub(crate) fn big(value: i64) -> Node {
    let constvalue = Some(value.into());
    Const { consttype: t::INT8OID, constvalue, ..Default::default() }.into()
}

#[test]
fn rows_in_order_and_back() {
    let mut kit = Kit::new(FUNCTIONS);
    let list = [[Some(1), Some(3)], [Some(2), None], [Some(3), Some(1)], [Some(4), Some(3)]];
    let r = table(&mut kit, "r", &list);
    let tree = sort(read(1, vec![]), &[(2, LT), (1, GT)]);
    let steps = [(3, true), (2, false), (0, true), (1, false)];
    let all = fetches(&mut kit, statement(&[r], tree.into(), 0), &steps).unwrap();
    assert_eq!(
        all,
        [
            vec![Some(3), Some(4), Some(1)],
            vec![Some(4), Some(3)],
            vec![Some(4), Some(1), Some(2)],
            vec![Some(2)],
        ]
    );
    let tree = sort(read(1, vec![]), &[(2, GT)]);
    let all = first(rows(&mut kit, statement(&[r], tree.into(), 0)));
    assert_eq!(all, [2, 1, 4, 3].map(Some));
}

#[test]
fn a_sort_that_starts_again_knows_how_many_rows_are_wanted() {
    let mut kit = Kit::new(FUNCTIONS);
    let list: Vec<[i32; 2]> = (1..=9).map(|i| [i, (i * 4) % 10]).collect();
    let r = table(&mut kit, "r", &some(&list));
    let counts = table(&mut kit, "counts", &some(&[[1, 0], [4, 0], [2, 0]]));
    // Which is the greatest of the first `a` rows, for each `a` of the other table.
    let count = teseladb_rel_nodes::FuncExpr {
        funcid: teseladb_rel_core::functions::F_INT8_INT4,
        funcresulttype: t::INT8OID,
        args: vec![param(0, t::INT4OID)],
        ..Default::default()
    };
    let mut inner = limit(sort(read(1, vec![]), &[(2, LT)]).into(), count.into());
    inner.plan.all_param = [0].into_iter().collect();
    let link = teseladb_rel_nodes::SubPlan {
        plan_id: 1,
        par_param: vec![Node::IntItem(0)],
        args: vec![var(2, 1)],
        first_col_type: t::INT4OID,
        ..sublink(teseladb_rel_nodes::SubLinkType::ArraySublink)
    };
    let length = teseladb_rel_nodes::FuncExpr {
        funcid: teseladb_rel_core::functions::F_CARDINALITY,
        funcresulttype: t::INT4OID,
        args: vec![link.into()],
        ..Default::default()
    };
    let scan = Scan { plan: plan(vec![length.into()]), scanrelid: 2 };
    let mut stmt = statement(&[r, counts], SeqScan { scan }.into(), 1);
    stmt.subplans = vec![inner.into()];
    assert_eq!(first(rows(&mut kit, stmt)), [1, 4, 2].map(Some));
}

#[test]
fn kept_rows_are_read_again() {
    let mut kit = Kit::new(FUNCTIONS);
    let r = table(&mut kit, "r", &some(&[[1, 0], [2, 0], [3, 0]]));
    let tree = Material { plan: over(read(1, vec![])) };
    let steps = [(2, true), (1, false), (0, true), (0, false), (1, true)];
    let all = fetches(&mut kit, statement(&[r], tree.into(), 0), &steps).unwrap();
    let some = |list: &[i32]| list.iter().map(|n| Some(*n)).collect::<Vec<_>>();
    assert_eq!(all, [some(&[1, 2]), some(&[1]), some(&[2, 3]), some(&[3, 2, 1]), some(&[1])]);
}

#[test]
fn rows_in_order_by_some_columns_are_put_in_order_by_more() {
    let mut kit = Kit::new(FUNCTIONS);
    // Short groups, and a long one that is sorted by itself.
    let group = |i: i32| if (100..350).contains(&i) { 2 } else { i / 40 };
    let list: Vec<[i32; 2]> = (1..=400).map(|i| [group(i), (i * 37) % 101]).collect();
    let mut wanted = list.clone();
    wanted.sort_unstable();
    let r = table(&mut kit, "r", &some(&list));
    let tree =
        IncrementalSort { sort: sort(read(1, vec![]), &[(1, LT), (2, LT)]), n_presorted_cols: 1 };
    let all = rows(&mut kit, statement(&[r], tree.clone().into(), 0)).unwrap();
    let wanted: Vec<Vec<_>> = wanted.iter().map(|r| r.map(Some).to_vec()).collect();
    assert_eq!(all, wanted);
    for count in [1, 20, 33, 70, 99, 150, 380, 1000] {
        let tree = limit(tree.clone().into(), big(count));
        let all = rows(&mut kit, statement(&[r], tree.into(), 0)).unwrap();
        assert_eq!(all, wanted[..wanted.len().min(count as usize)]);
    }
}

/// `a` with the rows from 1 to 8 and their remainder by 4, and `b` with the remainder by 5 of 1 to 9, but nothing for 3.
pub(crate) fn sides(kit: &mut Kit) -> [Oid; 2] {
    let a: Vec<_> = (1..=8).map(|i| [Some(i), Some(i % 4)]).collect();
    let b: Vec<_> = (1..=9).map(|i| [(i != 3).then_some(i % 5), Some(i)]).collect();
    [table(kit, "a", &a), table(kit, "b", &b)]
}

/// Joins two of [`sides`] by hash: the column 2 of `a` with the column 1 of `b`.
pub(super) fn hash_join(
    outer: (Node, i16),
    inner: (Node, i16),
    kind: JoinType,
    list: Vec<Node>,
) -> HashJoin {
    let mut table = over(inner.0);
    table.total_cost = 10.0;
    let hash = Hash { plan: table, hashkeys: vec![var(OUTER, inner.1)], ..Default::default() };
    let plan = Plan { lefttree: Some(outer.0), righttree: Some(hash.into()), ..plan(list) };
    HashJoin {
        join: Join { plan, jointype: kind, ..Default::default() },
        hashclauses: vec![op(EQ, var(OUTER, outer.1), var(INNER, inner.1))],
        hashoperators: vec![Node::OidItem(Oid(EQ))],
        hashcollations: vec![Node::OidItem(Oid::INVALID)],
        hashkeys: vec![var(OUTER, outer.1)],
    }
}

pub(crate) fn pairs(list: &[(i32, i32)]) -> Vec<Vec<Option<i32>>> {
    let some = |n: i32| (n != 0).then_some(n);
    list.iter().map(|(a, b)| vec![some(*a), some(*b)]).collect()
}

#[test]
fn the_joins_by_hash() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut run = |tree: HashJoin| rows(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    let (a, b) = (|| (read(1, vec![]), 2), || (read(2, vec![]), 1));
    let list = || vec![var(OUTER, 1), var(INNER, 2)];
    // The double hashes by the remainder by 7: only the rows without a match come in another order.
    let mut all = run(hash_join(b(), a(), JoinType::JoinFull, vec![var(INNER, 1), var(OUTER, 2)]));
    let mut wanted = pairs(&[
        (5, 1),
        (1, 1),
        (6, 2),
        (2, 2),
        (0, 3),
        (0, 4),
        (8, 5),
        (4, 5),
        (5, 6),
        (1, 6),
        (6, 7),
        (2, 7),
        (7, 8),
        (3, 8),
        (0, 9),
    ]);
    assert_eq!(all, wanted);
    let late = (read(2, vec![op(GT, var(2, 2), int(5))]), 1);
    all = run(hash_join(a(), late, JoinType::JoinLeft, list()));
    wanted = pairs(&[(1, 6), (2, 7), (3, 8), (4, 0), (5, 6), (6, 7), (7, 8), (8, 0)]);
    assert_eq!(all, wanted);
    let one = |kind| vec![var(OUTER, if kind == JoinType::JoinSemi { 1 } else { 2 })];
    all = run(hash_join(a(), b(), JoinType::JoinSemi, one(JoinType::JoinSemi)));
    assert_eq!(all, (1..=8).map(|i| vec![Some(i)]).collect::<Vec<_>>());
    all = run(hash_join(b(), a(), JoinType::JoinAnti, one(JoinType::JoinAnti)));
    assert_eq!(all, [3, 4, 9].map(|i| vec![Some(i)]));
    // The same ones with the sides changed.
    all = run(hash_join(a(), b(), JoinType::JoinRightAnti, vec![var(INNER, 2)]));
    all.sort_unstable();
    assert_eq!(all, [3, 4, 9].map(|i| vec![Some(i)]));
    all = run(hash_join(b(), a(), JoinType::JoinRightSemi, vec![var(INNER, 1)]));
    all.sort_unstable();
    assert_eq!(all, (1..=8).map(|i| vec![Some(i)]).collect::<Vec<_>>());
    all = run(hash_join(a(), b(), JoinType::JoinRight, list()));
    all.sort_unstable();
    wanted = pairs(&[
        (5, 1),
        (1, 1),
        (6, 2),
        (2, 2),
        (0, 3),
        (0, 4),
        (8, 5),
        (4, 5),
        (5, 6),
        (1, 6),
        (6, 7),
        (2, 7),
        (7, 8),
        (3, 8),
        (0, 9),
    ]);
    wanted.sort_unstable();
    assert_eq!(all, wanted);
}

#[test]
fn an_empty_side_and_more_conditions() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut run = |tree: HashJoin| rows(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    let none = |n: u32| read(n, vec![op(GT, var(n as i32, 2), int(100))]);
    let list = || vec![var(OUTER, 1), var(INNER, 2)];
    let inner = JoinType::JoinInner;
    assert_eq!(run(hash_join((none(1), 2), (read(2, vec![]), 1), inner, list())).len(), 0);
    assert_eq!(run(hash_join((read(1, vec![]), 2), (none(2), 1), inner, list())).len(), 0);
    let left = JoinType::JoinLeft;
    assert_eq!(run(hash_join((read(1, vec![]), 2), (none(2), 1), left, list())).len(), 8);
    // A condition of the join leaves the row alone; one of the node leaves it out.
    let mut tree = hash_join((read(1, vec![]), 2), (read(2, vec![]), 1), left, list());
    tree.join.joinqual = vec![op(LT, var(OUTER, 1), int(3))];
    tree.join.plan.qual = vec![op(LT, var(OUTER, 1), int(5))];
    assert_eq!(run(tree), pairs(&[(1, 6), (1, 1), (2, 7), (2, 2), (3, 0), (4, 0)]));
}
