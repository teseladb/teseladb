//! The plans, the rows and the costs of groups are those `EXPLAIN` of the reference server gives for the same table.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_nodes::{
    Aggref, Alias, BoolExpr, Node, Query, RTEKind, RangeTblEntry, SortGroupClause, Var,
};

use super::testing::*;
use crate::info::target::make_entry;

const COUNT: Oid = Oid(2803);
/// `sum(int4)`, `max(int8)` and `min(int8)`.
const SUM: Oid = Oid(2108);
const MAX: Oid = Oid(2115);
const MIN: Oid = Oid(2131);

fn count() -> Node {
    Aggref {
        aggfnoid: COUNT,
        aggtype: t::INT8OID,
        aggstar: true,
        aggkind: b'n',
        ..Aggref::default()
    }
    .into()
}

fn over(aggfnoid: Oid, of: Oid, arg: Node) -> Node {
    Aggref {
        aggfnoid,
        aggtype: t::INT8OID,
        aggargtypes: vec![Node::OidItem(of)],
        args: vec![make_entry(arg, 1, None, false).into()],
        aggkind: b'n',
        ..Aggref::default()
    }
    .into()
}

/// Groups a query by some of the columns it gives, by their place.
fn grouped(mut query: Query, by: &[usize]) -> Query {
    query.group_clause = by.iter().map(|i| clause(&mut query.target_list[*i])).collect();
    query.has_aggs = query.target_list.iter().any(|e| format!("{e:?}").contains("Aggref"));
    query
}

fn distinct(mut query: Query, by: &[usize]) -> Query {
    query.distinct_clause = by.iter().map(|i| clause(&mut query.target_list[*i])).collect();
    query
}

/// The clause of a column, with the reference it has or the one of its place.
fn clause(node: &mut Node) -> Node {
    let Node::TargetEntry(e) = node else { panic!("a column") };
    if e.ressortgroupref == 0 {
        e.ressortgroupref = e.resno as u32;
    }
    let (eqop, sortop) = match &e.expr {
        Some(Node::Var(v)) if v.vartype == t::TEXTOID => (Oid(98), Oid(664)),
        Some(Node::Var(v)) if v.vartype == t::INT8OID => (BIG_EQ, BIG_LT),
        _ => (EQ, Oid(97)),
    };
    let tle_sort_group_ref = e.ressortgroupref;
    let hashable = true;
    SortGroupClause { tle_sort_group_ref, eqop, sortop, hashable, ..SortGroupClause::default() }
        .into()
}

const SCAN: &str = "[1.1, 1.2, 1.3, 1.4]";

#[test]
fn a_table_is_counted() {
    let mut one = one();
    let query = grouped(one.select(vec![count()], Vec::new()), &[]);
    assert_eq!(
        one.explain(query),
        format!(
            "Agg AggPlain (100.00..100.01 rows=1 width=8) [2803()]\n  \
             SeqScan (0.00..90.00 rows=4000 width=0) {SCAN}\n"
        )
    );
}

#[test]
fn groups_go_to_a_table_or_come_in_order() {
    let mut one = one();
    let query = grouped(one.select(vec![col(2), count()], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query.clone()),
        format!(
            "Agg AggHashed by [2] (110.00..111.00 rows=100 width=12) [-2.2, 2803()]\n  \
             SeqScan (0.00..90.00 rows=4000 width=4) {SCAN}\n"
        )
    );
    one.off("enable_hashagg");
    assert_eq!(
        one.explain(query),
        "Agg AggSorted by [1] (0.28..149.28 rows=100 width=12) [-2.1, 2803()]\n  \
         IndexOnlyScan one_a_n cond  (0.28..128.28 rows=4000 width=4) [-3.1, -3.2]\n"
    );
    let query = grouped(one.select(vec![col(3), over(MAX, t::INT8OID, col(4))], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query),
        "Agg AggSorted by [1] (329.32..364.32 rows=500 width=63) [-2.1, 2115(-2.2)]\n  \
         Sort by [1] with [664] (329.32..339.32 rows=4000 width=63) [-2.1, -2.2]\n    \
         SeqScan (0.00..90.00 rows=4000 width=63) [1.3, 1.4]\n"
    );
}

#[test]
fn groups_are_sorted_after_they_are_made() {
    let mut one = one();
    let query = one.select(vec![col(2), count()], Vec::new());
    let query = grouped(ordered(query, &[(col(2), false)]), &[0]);
    assert_eq!(
        one.explain(query),
        format!(
            "Sort by [1] with [97] (114.32..114.57 rows=100 width=12) [-2.1, -2.2]\n  \
             Agg AggHashed by [2] (110.00..111.00 rows=100 width=12) [-2.2, 2803()]\n    \
             SeqScan (0.00..90.00 rows=4000 width=4) {SCAN}\n"
        )
    );
}

#[test]
fn the_order_of_an_index_serves_whatever_the_order_of_the_groups_is() {
    let mut one = one();
    one.off("enable_hashagg");
    let query = grouped(one.select(vec![col(4), col(2), count()], Vec::new()), &[0, 1]);
    assert_eq!(
        one.explain(query),
        "Agg AggSorted by [1, 2] (0.28..198.28 rows=4000 width=20) [-2.2, -2.1, 2803()]\n  \
         IndexOnlyScan one_a_n cond  (0.28..128.28 rows=4000 width=12) [-3.1, -3.2]\n"
    );
}

#[test]
fn groups_without_aggregates_are_only_told_apart() {
    let mut one = one();
    let query = grouped(one.select(vec![col(2)], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query),
        format!(
            "Agg AggHashed by [2] (100.00..101.00 rows=100 width=4) [-2.2]\n  \
             SeqScan (0.00..90.00 rows=4000 width=4) {SCAN}\n"
        )
    );
    let query = grouped(one.select(vec![col(2), col(4)], Vec::new()), &[0, 1]);
    assert_eq!(
        one.explain(query),
        "Group by [1, 2] (0.28..148.28 rows=4000 width=12) [-2.1, -2.2]\n  \
         IndexOnlyScan one_a_n cond  (0.28..128.28 rows=4000 width=12) [-3.1, -3.2]\n"
    );
}

/// `SELECT a, count(*) FROM one GROUP BY a HAVING …`, with the columns of the groups as the analysis leaves them.
fn having(one: &mut One, quals: impl FnOnce(&mut One, Node) -> Vec<Node>) -> Query {
    let mut query = grouped(one.select(vec![col(2), count()], Vec::new()), &[0]);
    let of_group: Node =
        Var { varno: 2, varattno: 1, vartype: t::INT4OID, vartypmod: -1, ..Var::default() }.into();
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteGroup,
        groupexprs: vec![col(2)],
        eref: Some(Box::new(Alias { aliasname: Some("*GROUP*".into()), ..Alias::default() })),
        ..RangeTblEntry::default()
    };
    query.rtable.push(entry.into());
    query.has_group_rte = true;
    let Node::TargetEntry(first) = &mut query.target_list[0] else { panic!("a column") };
    first.expr = Some(of_group.clone());
    let quals = quals(one, of_group);
    query.having_qual = Some(BoolExpr { args: quals, ..BoolExpr::default() }.into());
    query
}

#[test]
fn a_condition_of_having_that_needs_no_group_goes_before_them() {
    let mut one = one();
    let query = having(&mut one, |one, a| {
        let (seven, two) = (one.value(t::INT4OID, 7), one.value(t::INT8OID, 2i64));
        vec![op(EQ, t::BOOLOID, a, seven), op(BIG_GT, t::BOOLOID, count(), two)]
    });
    let text = one.explain(query);
    assert!(text.contains("filter 413(2803(), 2)\n"), "{text}");
    assert!(text.contains("IndexOnlyScan one_a_n cond 96(-3.1, 7)"), "{text}");
}

#[test]
fn a_condition_that_compares_otherwise_than_the_groups_waits_for_them() {
    let mut one = one();
    let query = having(&mut one, |one, a| {
        let seven = one.value(t::INT4OID, 7);
        vec![op(EQ, t::BOOLOID, a, seven)]
    });
    let conflicts = |one: &mut One, query: &Query, eqop: Oid| {
        let mut query = query.clone();
        let Node::SortGroupClause(clause) = &mut query.group_clause[0] else { panic!("a clause") };
        clause.eqop = eqop;
        let quals = vec![query.having_qual.take().unwrap()];
        query.having_qual = Some(Node::List(quals));
        super::group_conflicts::having_conflicts(&mut one.kit.session, &query, 2).unwrap()
    };
    assert_eq!(conflicts(&mut one, &query, EQ), [false]);
    // An equality of another family makes other groups.
    assert_eq!(conflicts(&mut one, &query, Oid(98)), [true]);
}

#[test]
fn a_condition_without_groups_is_looked_at_before_and_after() {
    let mut one = one();
    let seven = one.value(t::INT4OID, 7);
    let mut query = grouped(one.select(vec![count()], Vec::new()), &[]);
    query.having_qual = Some(op(EQ, t::BOOLOID, param(), seven));
    assert_eq!(
        one.explain(query),
        format!(
            "Agg AggPlain (100.00..100.02 rows=1 width=8) [2803()] filter 96($1, 7)\n  \
             ResultPlan once 96($1, 7) (0.00..90.00 rows=4000 width=0) []\n    \
             SeqScan (0.00..90.00 rows=4000 width=0) {SCAN}\n"
        )
    );
}

#[test]
fn equal_rows_are_given_once() {
    let mut one = one();
    let query = distinct(one.select(vec![col(2)], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query),
        format!(
            "Agg AggHashed by [2] (100.00..101.00 rows=100 width=4) [-2.2]\n  \
             SeqScan (0.00..90.00 rows=4000 width=4) {SCAN}\n"
        )
    );
    let query = one.select(vec![col(2), col(4)], Vec::new());
    let query = distinct(ordered(query, &[(col(2), false), (col(4), false)]), &[0, 1]);
    assert_eq!(
        one.explain(query),
        "Unique by [1, 2] (0.28..148.28 rows=4000 width=12) [-2.1, -2.2]\n  \
         IndexOnlyScan one_a_n cond  (0.28..128.28 rows=4000 width=12) [-3.1, -3.2]\n"
    );
    let constant = one.value(t::INT4OID, 1);
    let query = distinct(one.select(vec![constant], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query),
        "Limit (0.00..0.02 rows=1 width=4) [1]\n  SeqScan (0.00..90.00 rows=4000 width=4) [1]\n"
    );
}

#[test]
fn an_aggregate_that_is_there_twice_is_worked_out_once() {
    let mut one = one();
    let sum = over(SUM, t::INT4OID, col(2));
    let columns = vec![count(), sum.clone(), sum, over(MIN, t::INT8OID, col(4))];
    let query = grouped(one.select(columns, Vec::new()), &[]);
    let plan = one.plan(query, 0).unwrap();
    let tlist = &plan.plan_tree.as_ref().and_then(Node::plan).unwrap().targetlist;
    let numbers = tlist.iter().filter_map(|node| match node {
        Node::TargetEntry(e) => match &e.expr {
            Some(Node::Aggref(a)) => Some((a.aggno, a.aggtransno, a.aggtranstype)),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(
        numbers.collect::<Vec<_>>(),
        [(0, 0, t::INT8OID), (1, 1, t::INT8OID), (1, 1, t::INT8OID), (2, 2, t::INT8OID)]
    );
}

#[test]
fn many_groups_go_to_the_disk() {
    let mut one = one();
    one.kit.session.guc.set("work_mem", "64");
    let query = grouped(one.select(vec![col(4), count()], Vec::new()), &[0]);
    assert_eq!(
        one.explain(query),
        format!(
            "Agg AggHashed by [4] (315.00..386.25 rows=4000 width=16) [-2.4, 2803()]\n  \
             SeqScan (0.00..90.00 rows=4000 width=8) {SCAN}\n"
        )
    );
}
