//! Joins by a loop and by the order of their sides, rows kept by parameters, groups and set operations. The expected rows
//! are those the reference gave.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_nodes::{
    Group, Join, JoinType, Memoize, MergeJoin, NestLoop, NestLoopParam, Node, Plan, SetOp,
    SetOpCmd, SetOpStrategy, Unique, Var,
};
use teseladb_rel_testkit::Kit;

use super::sort_tests::{INNER, OUTER, over, pairs, read, sides, some, sort, statement, table};
use super::tests::{EQ, FUNCTIONS, GT, LT, boolean, int, op, param, plan, rows, var};

/// The family of the operators of integers in a tree.
const INTEGERS: Oid = Oid(1976);

pub(super) fn join(outer: Node, inner: Node, kind: JoinType, list: Vec<Node>) -> Join {
    let mut plan = plan(list);
    let params = [&outer, &inner].map(|n| n.plan().unwrap().all_param.clone());
    plan.all_param = params[0].union(&params[1]);
    (plan.lefttree, plan.righttree) = (Some(outer), Some(inner));
    let inner_unique = kind == JoinType::JoinSemi;
    Join { plan, jointype: kind, inner_unique, ..Default::default() }
}

/// Joins two of [`sides`], each one sorted by the column it is joined by.
fn merge(outer: (Node, i16), inner: (Node, i16), kind: JoinType, list: Vec<Node>) -> MergeJoin {
    let clause = op(EQ, var(OUTER, outer.1), var(INNER, inner.1));
    let sorted = |(node, column)| Node::from(sort(node, &[(column, LT)]));
    MergeJoin {
        join: join(sorted(outer), sorted(inner), kind, list),
        skip_mark_restore: kind == JoinType::JoinSemi,
        mergeclauses: vec![clause],
        merge_families: vec![INTEGERS],
        merge_collations: vec![Oid::INVALID],
        merge_reversals: vec![false],
        merge_nulls_first: vec![false],
    }
}

fn firsts(list: &[i32]) -> Vec<Vec<Option<i32>>> {
    list.iter().map(|n| vec![Some(*n)]).collect()
}

#[test]
fn the_joins_by_order() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut run = |tree: MergeJoin| rows(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    let (a, b) = (|| (read(1, vec![]), 2), || (read(2, vec![]), 1));
    let list = || vec![var(OUTER, 1), var(INNER, 2)];
    let both = [
        (4, 5),
        (8, 5),
        (5, 1),
        (5, 6),
        (1, 1),
        (1, 6),
        (2, 2),
        (2, 7),
        (6, 2),
        (6, 7),
        (7, 8),
        (3, 8),
    ];
    // The rows of a sort with equal values come as this one leaves them, so they are compared sorted.
    let sorted = |mut rows: Vec<Vec<Option<i32>>>| {
        rows.sort_unstable();
        rows
    };
    let wanted = sorted(pairs(&both));
    assert_eq!(sorted(run(merge(a(), b(), JoinType::JoinInner, list()))), wanted);
    let wanted = sorted(pairs(&[&both[..], &[(0, 4), (0, 9), (0, 3)]].concat()));
    for kind in [JoinType::JoinRight, JoinType::JoinFull] {
        let all = run(merge(a(), b(), kind, list()));
        assert_eq!(all[12..].iter().map(|r| r[0]).collect::<Vec<_>>(), [None; 3]);
        assert_eq!(sorted(all), wanted);
    }
    let mut late = merge(a(), b(), JoinType::JoinLeft, list());
    late.join.joinqual = vec![op(GT, var(INNER, 2), int(5))];
    let wanted = pairs(&[(1, 6), (2, 7), (3, 8), (4, 0), (5, 6), (6, 7), (7, 8), (8, 0)]);
    assert_eq!(sorted(run(late)), wanted);
    let one = || vec![var(OUTER, 1)];
    assert_eq!(
        sorted(run(merge(a(), b(), JoinType::JoinSemi, one()))),
        firsts(&[1, 2, 3, 4, 5, 6, 7, 8])
    );
    let anti = merge(b(), a(), JoinType::JoinAnti, vec![var(OUTER, 2)]);
    assert_eq!(sorted(run(anti)), firsts(&[3, 4, 9]));
    let anti = merge(a(), b(), JoinType::JoinRightAnti, vec![var(INNER, 2)]);
    assert_eq!(sorted(run(anti)), firsts(&[3, 4, 9]));
}

#[test]
fn a_full_join_that_never_meets() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut tree = merge(
        (read(1, vec![op(LT, var(1, 1), int(3))]), 1),
        (read(2, vec![op(LT, var(2, 2), int(3))]), 2),
        JoinType::JoinFull,
        vec![var(OUTER, 1), var(INNER, 2)],
    );
    tree.join.joinqual = vec![boolean(false)];
    tree.mergeclauses.clear();
    let all = rows(&mut kit, statement(&sides, tree.clone().into(), 0)).unwrap();
    assert_eq!(all, pairs(&[(0, 1), (0, 2), (1, 0), (2, 0)]));
    tree.join.joinqual = vec![op(LT, var(OUTER, 1), int(3))];
    let error = rows(&mut kit, statement(&sides, tree.into(), 0)).unwrap_err();
    assert_eq!(error.message, "FULL JOIN is only supported with merge-joinable join conditions");
}

fn nest(outer: Node, inner: Node, kind: JoinType, given: Vec<(i32, i16)>) -> NestLoop {
    let param = |(paramno, varattno)| {
        let var = Var { varno: OUTER, varattno, vartype: t::INT4OID, ..Default::default() };
        NestLoopParam { paramno, paramval: Some(Box::new(var)) }.into()
    };
    let list = vec![var(OUTER, 1), var(INNER, 2)];
    NestLoop {
        join: join(outer, inner, kind, list),
        nest_params: given.into_iter().map(param).collect(),
    }
}

/// The rows of `b` whose first column is the parameter 0.
fn inner_by_param() -> Node {
    let mut node = read(2, vec![op(EQ, var(2, 1), param(0, t::INT4OID))]);
    if let Node::SeqScan(scan) = &mut node {
        scan.scan.plan.all_param = [0].into_iter().collect();
        scan.scan.plan.ext_param = [0].into_iter().collect();
    }
    node
}

const LOOPED: [(i32, i32); 12] = [
    (1, 1),
    (1, 6),
    (2, 2),
    (2, 7),
    (3, 8),
    (4, 5),
    (5, 1),
    (5, 6),
    (6, 2),
    (6, 7),
    (7, 8),
    (8, 5),
];

#[test]
fn the_joins_by_a_loop() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut run = |tree: NestLoop| rows(&mut kit, statement(&sides, tree.into(), 1)).unwrap();
    let given = || vec![(0, 2)];
    let tree = nest(read(1, vec![]), inner_by_param(), JoinType::JoinInner, given());
    assert_eq!(run(tree), pairs(&LOOPED));
    let late = read(2, vec![op(GT, var(2, 2), int(5))]);
    let mut tree = nest(read(1, vec![]), late, JoinType::JoinLeft, vec![]);
    tree.join.joinqual = vec![op(EQ, var(OUTER, 2), var(INNER, 1))];
    let wanted = [(1, 6), (2, 7), (3, 8), (4, 0), (5, 6), (6, 7), (7, 8), (8, 0)];
    assert_eq!(run(tree), pairs(&wanted));
    let mut tree = nest(read(2, vec![]), read(1, vec![]), JoinType::JoinAnti, vec![]);
    tree.join.joinqual = vec![op(EQ, var(OUTER, 1), var(INNER, 2))];
    tree.join.plan.targetlist = super::tests::targets(vec![var(OUTER, 2)]);
    assert_eq!(run(tree), firsts(&[3, 4, 9]));
    let tree = nest(read(1, vec![]), inner_by_param(), JoinType::JoinSemi, given());
    assert_eq!(run(tree).len(), 8);
}

#[test]
fn rows_kept_by_parameters() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let kept = |binary_mode, singlerow| Memoize {
        plan: over(inner_by_param()),
        num_keys: 1,
        hash_operators: vec![Oid(EQ)],
        collations: vec![Oid::INVALID],
        param_exprs: vec![param(0, t::INT4OID)],
        singlerow,
        binary_mode,
        keyparamids: [0].into_iter().collect(),
        ..Default::default()
    };
    let mut run = |memoize: Memoize, kind| {
        let tree = nest(read(1, vec![]), memoize.into(), kind, vec![(0, 2)]);
        rows(&mut kit, statement(&sides, tree.into(), 1)).unwrap()
    };
    for binary in [false, true] {
        assert_eq!(run(kept(binary, false), JoinType::JoinInner), pairs(&LOOPED));
        assert_eq!(run(kept(binary, true), JoinType::JoinSemi).len(), 8);
    }
    // With no memory at all nothing is kept, and the rows are the same.
    kit.session.guc.set("work_mem", "0");
    let tree = nest(read(1, vec![]), kept(false, false).into(), JoinType::JoinInner, vec![(0, 2)]);
    assert_eq!(rows(&mut kit, statement(&sides, tree.into(), 1)).unwrap(), pairs(&LOOPED));
}

#[test]
fn one_row_of_each_group() {
    let mut kit = Kit::new(FUNCTIONS);
    let list = some(&[[2, 1], [1, 1], [2, 2], [1, 1], [3, 5]]);
    let r = table(&mut kit, "r", &list);
    let sorted = || Node::from(sort(read(1, vec![]), &[(1, LT), (2, LT)]));
    let unique = Unique {
        plan: over(sorted()),
        num_cols: 2,
        uniq_col_idx: vec![1, 2],
        uniq_operators: vec![Oid(EQ); 2],
        uniq_collations: vec![Oid::INVALID; 2],
    };
    let all = rows(&mut kit, statement(&[r], unique.into(), 0)).unwrap();
    assert_eq!(all, pairs(&[(1, 1), (2, 1), (2, 2), (3, 5)]));
    let group = Group {
        plan: Plan { qual: vec![op(GT, var(OUTER, 1), int(1))], ..over(sorted()) },
        num_cols: 1,
        grp_col_idx: vec![1],
        grp_operators: vec![Oid(EQ)],
        grp_collations: vec![Oid::INVALID],
    };
    let all = rows(&mut kit, statement(&[r], group.into(), 0)).unwrap();
    assert_eq!(all, pairs(&[(2, 1), (3, 5)]));
}

#[test]
fn set_operations() {
    let mut kit = Kit::new(FUNCTIONS);
    let sides = sides(&mut kit);
    let mut run = |cmd, strategy, (left, right): ((u32, i16), (u32, i16))| {
        let side = |(number, column): (u32, i16)| {
            let mut node = read(number, vec![]);
            if let Node::SeqScan(scan) = &mut node {
                scan.scan.plan.targetlist =
                    super::tests::targets(vec![var(number as i32, column); 2]);
            }
            match strategy {
                SetOpStrategy::SetopSorted => sort(node, &[(1, LT)]).into(),
                SetOpStrategy::SetopHashed => node,
            }
        };
        let mut plan = over(side(left));
        plan.righttree = Some(side(right));
        let hashed = strategy == SetOpStrategy::SetopHashed;
        let tree = SetOp {
            plan,
            cmd,
            strategy,
            num_cols: 1,
            cmp_col_idx: vec![1],
            cmp_operators: vec![Oid(if hashed { EQ } else { LT })],
            cmp_collations: vec![Oid::INVALID],
            cmp_nulls_first: vec![false],
            num_groups: 10.0,
        };
        let all = rows(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
        let mut all: Vec<_> = all.into_iter().map(|r| r[0]).collect();
        if hashed {
            all.sort_unstable_by_key(|v| (v.is_none(), *v));
        }
        all
    };
    let some = |list: &[i32]| list.iter().map(|n| Some(*n)).collect::<Vec<_>>();
    let (a, b) = ((1, 2), (2, 1));
    use SetOpCmd::{SetopcmdExcept, SetopcmdExceptAll, SetopcmdIntersect, SetopcmdIntersectAll};
    for strategy in [SetOpStrategy::SetopSorted, SetOpStrategy::SetopHashed] {
        assert_eq!(run(SetopcmdExceptAll, strategy, (a, b)), some(&[0, 3]));
        assert_eq!(run(SetopcmdIntersectAll, strategy, (a, b)), some(&[0, 1, 1, 2, 2, 3]));
        assert_eq!(run(SetopcmdExcept, strategy, (a, b)), []);
        assert_eq!(run(SetopcmdIntersect, strategy, (a, b)), some(&[0, 1, 2, 3]));
        assert_eq!(run(SetopcmdExceptAll, strategy, (b, a)), [Some(4), Some(4), None]);
    }
}
