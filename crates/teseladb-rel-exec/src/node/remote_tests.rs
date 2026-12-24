//! Tables read where their rows are, with plans made by hand: the ranges and this node have to give the same rows.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, SqlResult, functions as f};
use teseladb_rel_nodes::{
    Agg, AggSplit, AggStrategy, Aggref, BoolExpr, BoolExprType, Const, INDEX_VAR, IndexScan,
    JoinType, Limit, LookupJoin, NestLoop, NestLoopParam, Node, NullTest, NullTestType, Param,
    ParamKind, Plan, RemoteScan, ScalarArrayOpExpr, Scan, ScanDirection,
};
use teseladb_rel_testkit::{Kit, Remote};

use super::agg::tests::{call, count_and_sum, group, kit_with, text};
use super::join_tests::join;
use super::scan_tests::classes;
use super::sort_tests::{INNER, OUTER, big, over, read, sort, statement, table};
use super::tests::{EQ, GT, LT, PLUS, int, op, param, plan, rows, var};
use crate::remote::sends;

fn kit() -> (Kit, Oid) {
    let mut kit = kit_with(&[]);
    let list: Vec<_> = (1..=30).map(|a| [Some(a), (a % 5 != 0).then_some(a % 3)]).collect();
    let table = table(&mut kit, "t", &list);
    (kit, table)
}

fn remote(sent: Vec<Node>, qual: Vec<Node>) -> Node {
    let list = vec![var(1, 1), var(1, 2)];
    let scan = Scan { plan: Plan { qual, ..plan(list) }, scanrelid: 1 };
    RemoteScan { scan, remotequal: sent }.into()
}

fn not(node: Node) -> Node {
    BoolExpr { boolop: BoolExprType::NotExpr, args: vec![node], ..BoolExpr::default() }.into()
}

fn either(args: Vec<Node>) -> Node {
    BoolExpr { boolop: BoolExprType::OrExpr, args, ..BoolExpr::default() }.into()
}

fn is_null(arg: Node, nulltesttype: NullTestType) -> Node {
    NullTest { arg: Some(arg), nulltesttype, ..NullTest::default() }.into()
}

fn among(column: Node, values: &[Option<i32>], operator: u32, use_or: bool) -> Node {
    let values = values.iter().map(|v| v.map(Datum::from)).collect();
    let array = teseladb_rel_core::array::Array::vector(t::INT4OID, values);
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(t::INT4OID).unwrap();
    let list = Const {
        consttype: t::INT4ARRAYOID,
        constvalue: Some(array.to_datum(layout).unwrap()),
        ..Const::default()
    };
    let args = vec![column, list.into()];
    let opfuncid = if operator == EQ { f::F_INT4EQ } else { f::F_INT4LT };
    ScalarArrayOpExpr { opno: Oid(operator), opfuncid, use_or, args, ..Default::default() }.into()
}

/// The rows with the ranges working and without them, which are the same, and how many times the ranges worked.
fn both(kit: &mut Kit, table: Oid, tree: &Node) -> (SqlResult<Vec<String>>, u64) {
    let here = text(kit, statement(&[table], tree.clone(), 0));
    *kit.session.slot::<Remote>() = Remote { on: true, ..Remote::default() };
    let there = text(kit, statement(&[table], tree.clone(), 0));
    assert_eq!(here, there);
    let remote = std::mem::take(kit.session.slot::<Remote>());
    (there, remote.filters + remote.groups)
}

#[test]
fn the_ranges_leave_out_the_same_rows_as_the_node() {
    let (mut kit, table) = kit();
    let (a, b) = (|| var(1, 1), || var(1, 2));
    let conditions = [
        (vec![op(LT, a(), int(4))], 3),
        (vec![op(GT, int(4), a())], 3),
        (vec![op(LT, a(), b())], 0),
        (vec![op(EQ, b(), int(1)), op(LT, a(), int(20))], 6),
        (vec![either(vec![op(EQ, a(), int(7)), op(EQ, b(), int(2))])], 9),
        (vec![not(op(EQ, b(), int(1)))], 16),
        (vec![is_null(b(), NullTestType::IsNull)], 6),
        (vec![is_null(b(), NullTestType::IsNotNull)], 24),
        (vec![among(a(), &[Some(3), None, Some(9), Some(99)], EQ, true)], 2),
        (vec![among(a(), &[Some(3), Some(9)], LT, false)], 2),
        (vec![among(a(), &[], EQ, true)], 0),
        (vec![among(a(), &[], LT, false)], 30),
        (vec![op(LT, a(), int(None))], 0),
    ];
    for (sent, count) in conditions {
        let tree = remote(sent.clone(), vec![]);
        let (rows, times) = both(&mut kit, table, &tree);
        assert_eq!((rows.unwrap().len(), times), (count, 1), "{sent:?}");
        for one in &sent {
            assert!(sends(&mut kit.session, 1, one).unwrap());
        }
    }
    // A null below a `NOT` is not the same as a false one: it is looked at here.
    for sent in [not(op(LT, a(), int(None))), not(among(a(), &[Some(3), None], EQ, true))] {
        let (rows, times) = both(&mut kit, table, &remote(vec![sent], vec![]));
        assert_eq!((rows.unwrap().len(), times), (0, 0));
    }
}

#[test]
fn what_the_ranges_cannot_look_at_is_not_sent() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    let a = || var(1, 1);
    let sum = op(PLUS, a(), int(1));
    for qual in [
        op(LT, sum.clone(), int(4)),
        op(LT, a(), sum.clone()),
        op(LT, a(), var(2, 1)),
        op(LT, var(1, -1), int(3)),
        not(op(LT, a(), sum)),
        op(LT, int(1), int(2)),
    ] {
        assert!(!sends(s, 1, &qual).unwrap(), "{qual:?}");
    }
}

#[test]
fn the_rest_of_the_conditions_are_looked_at_here() {
    let (mut kit, table) = kit();
    let odd = op(EQ, op(PLUS, var(1, 1), var(1, 2)), int(4));
    let tree = remote(vec![op(LT, var(1, 1), int(20))], vec![odd]);
    let (rows, times) = both(&mut kit, table, &tree);
    assert_eq!((rows.unwrap(), times), (vec!["2,2".to_owned(), "3,0".to_owned()][..1].to_vec(), 1));
}

#[test]
fn a_condition_with_a_parameter_takes_its_value_when_it_starts() {
    let (mut kit, table) = kit();
    kit.session.slot::<Remote>().on = true;
    let of = Param {
        paramkind: ParamKind::ParamExtern,
        paramid: 1,
        paramtype: t::INT4OID,
        paramtypmod: -1,
        ..Param::default()
    };
    let stmt = statement(&[table], remote(vec![op(LT, var(1, 1), of.into())], vec![]), 0);
    let stmt = std::rc::Rc::new(stmt);
    for value in [3, 9] {
        let params = std::rc::Rc::new([(t::INT4OID, Some(Datum::from(value)))]);
        let mut running = crate::execute(&mut kit.session, stmt.clone(), params).unwrap();
        let mut dest = teseladb_rel_nodes::pipeline::Collect::default();
        running.run(&mut kit.session, true, 0, &mut dest).unwrap();
        running.finish(&mut kit.session).unwrap();
        assert_eq!(dest.rows.len() as i32, value - 1);
    }
    assert_eq!(kit.session.slot::<Remote>().filters, 2);
}

/// The two phases of some groups, the first one where the rows are.
fn two_phases(child: Node, columns: &[i16], calls: Vec<Node>) -> Node {
    let strategy = if columns.is_empty() { AggStrategy::AggPlain } else { AggStrategy::AggHashed };
    let keys: Vec<_> = columns.iter().map(|c| var(OUTER, *c)).collect();
    let states = calls.iter().map(|node| {
        let Node::Aggref(of) = node else { panic!("an aggregate") };
        Aggref { aggsplit: AggSplit::AggsplitInitialSerial, ..(**of).clone() }.into()
    });
    let list: Vec<Node> = keys.into_iter().chain(states).collect();
    let first = Agg {
        aggsplit: AggSplit::AggsplitInitialSerial,
        ..group(child, strategy, columns, list.clone())
    };
    let width = columns.len();
    let through = (1..=list.len() as i16).map(|c| var(OUTER, c)).collect();
    let all_param = first.plan.all_param.clone();
    let own = Plan { lefttree: Some(first.into()), all_param, ..plan(through) };
    let first = RemoteScan { scan: Scan { plan: own, scanrelid: 1 }, remotequal: vec![] };
    let last = calls.iter().enumerate().map(|(i, node)| {
        let Node::Aggref(of) = node else { panic!("an aggregate") };
        let state = var(OUTER, (width + i) as i16 + 1);
        Aggref {
            aggsplit: AggSplit::AggsplitFinalDeserial,
            args: super::tests::targets(vec![state]),
            ..(**of).clone()
        }
        .into()
    });
    let by: Vec<_> = (1..=width as i16).collect();
    let list = by.iter().map(|c| var(OUTER, *c)).chain(last).collect();
    let last = Agg {
        aggsplit: AggSplit::AggsplitFinalDeserial,
        ..group(first.into(), strategy, &by, list)
    };
    if columns.is_empty() {
        return last.into();
    }
    let list = last.plan.targetlist.clone();
    let sorted = sort(last.into(), &[(1, LT)]);
    let list = (1..=list.len() as i16).map(|c| var(OUTER, c)).collect::<Vec<_>>();
    let plan = Plan { targetlist: super::tests::targets(list), ..sorted.plan.clone() };
    teseladb_rel_nodes::Sort { plan, ..sorted }.into()
}

#[test]
fn the_ranges_add_up_the_same_groups_as_the_node() {
    let (mut kit, table) = kit();
    let some = || vec![op(LT, var(1, 1), int(11))];
    for (child, columns, expected) in [
        (read(1, vec![]), &[2][..], "0,8,120 1,8,110 2,8,130 ,6,105"),
        (read(1, some()), &[2], "0,3,18 1,3,12 2,2,10 ,2,15"),
        (remote(some(), vec![]), &[2], "0,3,18 1,3,12 2,2,10 ,2,15"),
        (read(1, some()), &[], "10,55"),
        (read(1, vec![op(LT, var(1, 1), int(0))]), &[], "0,"),
        (read(1, vec![op(LT, var(1, 1), int(0))]), &[2], ""),
    ] {
        let tree = two_phases(child, columns, count_and_sum(1));
        let (rows, times) = both(&mut kit, table, &tree);
        assert_eq!((&rows.unwrap().join(" ")[..], times), (expected, 1));
    }
    let greatest = call(f::F_MAX_INT4, vec![var(OUTER, 1)], 0);
    let count = call(f::F_COUNT_ANY, vec![var(OUTER, 2)], 1);
    let tree = two_phases(read(1, vec![]), &[], vec![greatest.into(), count.into()]);
    let (rows, times) = both(&mut kit, table, &tree);
    assert_eq!((rows.unwrap(), times), (vec!["30,24".to_owned()], 1));
}

#[test]
fn groups_the_ranges_cannot_add_up_are_added_up_here() {
    let (mut kit, table) = kit();
    // The sum of a sum, and a condition that is not sent.
    let sum = call(f::F_SUM_INT4, vec![op(PLUS, var(OUTER, 1), int(1))], 0);
    let condition = op(LT, op(PLUS, var(1, 1), int(0)), int(3));
    for (child, sum, expected) in [
        (read(1, vec![]), sum, "495"),
        (read(1, vec![condition]), call(f::F_SUM_INT4, vec![var(OUTER, 1)], 0), "3"),
    ] {
        let tree = two_phases(child, &[], vec![sum.into()]);
        let (rows, times) = both(&mut kit, table, &tree);
        assert_eq!((rows.unwrap(), times), (vec![expected.to_owned()], 0));
    }
}

#[test]
fn a_remote_scan_below_a_join_starts_again() {
    let (mut kit, table) = kit();
    kit.session.slot::<Remote>().on = true;
    let inner = remote(vec![op(LT, var(1, 1), int(3))], vec![]);
    let outer = read(1, vec![op(LT, var(1, 1), int(4))]);
    let list = vec![var(OUTER, 1), var(INNER, 1)];
    let nest =
        NestLoop { join: join(outer, inner, JoinType::JoinInner, list), nest_params: vec![] };
    let found = rows(&mut kit, statement(&[table], nest.into(), 0)).unwrap();
    assert_eq!(found, [[1, 1], [1, 2], [2, 1], [2, 2], [3, 1], [3, 2]].map(|r| r.map(Some)));
    assert_eq!(kit.session.slot::<Remote>().filters, 3);
}

/// `t (a, b)` with `a` from 1 to `many` and `b` one of every other key of `u (a, b)`, which has 40 rows by its primary key.
fn to_look_up(many: i32) -> (Kit, [Oid; 2], Oid) {
    let mut kit = kit_with(&[]);
    let list: Vec<_> = (1..=many).map(|a| [Some(a), (a % 9 != 0).then_some(a % 60)]).collect();
    let outer = table(&mut kit, "t", &list);
    let inner = kit.table("u", &[("a", t::INT4OID), ("b", t::INT4OID)], &["a"]);
    kit.rows(inner, (0..40).map(|a| vec![Some(a.into()), Some((a * 10).into())]).collect());
    let index = kit.session.relation(inner).unwrap().indexes[0];
    classes(&mut kit, index, &[Oid(1978)]);
    (kit, [outer, inner], index)
}

fn look_up(kind: JoinType, index: Oid, batchrows: i32) -> Node {
    let key = param(0, t::INT4OID);
    let inner = IndexScan {
        scan: Scan {
            plan: Plan { all_param: [0].into_iter().collect(), ..plan(vec![var(2, 1), var(2, 2)]) },
            scanrelid: 2,
        },
        indexid: index,
        indexqual: vec![op(EQ, var(INDEX_VAR, 1), key.clone())],
        indexqualorig: vec![op(EQ, var(2, 1), key)],
        indexorderdir: ScanDirection::ForwardScanDirection,
        ..IndexScan::default()
    };
    let Node::Var(paramval) = var(OUTER, 2) else { panic!("a column") };
    let given = NestLoopParam { paramno: 0, paramval: Some(paramval) };
    let list = match kind {
        JoinType::JoinAnti | JoinType::JoinSemi => vec![var(OUTER, 1), var(OUTER, 2)],
        _ => vec![var(OUTER, 1), var(INNER, 2)],
    };
    let mut join = join(read(1, vec![]), inner.into(), kind, list);
    join.plan.all_param = Default::default();
    let nest = NestLoop { join, nest_params: vec![given.into()] };
    LookupJoin { nest, batchrows }.into()
}

#[test]
fn many_rows_look_for_their_pairs_in_one_trip() {
    use JoinType::{JoinAnti, JoinInner, JoinLeft, JoinSemi};
    for (kind, count) in [(JoinInner, 124), (JoinLeft, 200), (JoinSemi, 124), (JoinAnti, 76)] {
        let (mut kit, tables, index) = to_look_up(200);
        let tree = |batch| statement(&tables, look_up(kind, index, batch), 1);
        let one_by_one = rows(&mut kit, tree(1)).unwrap();
        assert_eq!(one_by_one.len(), count, "{kind:?}");
        // The store does not find many at once.
        assert_eq!(rows(&mut kit, tree(64)).unwrap(), one_by_one);
        kit.session.slot::<Remote>().on = true;
        assert_eq!(rows(&mut kit, tree(64)).unwrap(), one_by_one);
        let trips = std::mem::take(&mut kit.session.slot::<Remote>().keys);
        assert_eq!(trips, [1, 7, 57, 57, 56], "{kind:?}");
    }
}

#[test]
fn who_wants_a_few_pairs_does_not_look_for_many() {
    let (mut kit, tables, index) = to_look_up(5000);
    kit.session.slot::<Remote>().on = true;
    let limit = Limit {
        plan: over(look_up(JoinType::JoinInner, index, 1024)),
        limit_count: Some(big(3)),
        ..Limit::default()
    };
    assert_eq!(rows(&mut kit, statement(&tables, limit.into(), 1)).unwrap().len(), 3);
    // One of the eight of the second trip is null.
    assert_eq!(kit.session.slot::<Remote>().keys, [1, 7]);
}

#[test]
fn a_lookup_that_is_not_of_a_whole_key_goes_one_by_one() {
    let (mut kit, tables, index) = to_look_up(50);
    kit.session.slot::<Remote>().on = true;
    let Node::LookupJoin(mut n) = look_up(JoinType::JoinInner, index, 64) else { panic!("a join") };
    let one_by_one =
        rows(&mut kit, statement(&tables, Node::LookupJoin(n.clone()), 1)).unwrap().len();
    kit.session.slot::<Remote>().keys.clear();
    let Some(Node::IndexScan(scan)) = &mut n.nest.join.plan.righttree else { panic!("a scan") };
    scan.indexqual = vec![op(LT, var(INDEX_VAR, 1), param(0, t::INT4OID))];
    let less = rows(&mut kit, statement(&tables, Node::LookupJoin(n), 1)).unwrap().len();
    assert!(less > one_by_one);
    assert!(kit.session.slot::<Remote>().keys.is_empty());
}
