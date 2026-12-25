//! The plans, the rows and the costs are those `EXPLAIN` of the reference server gives for a table of 4000 rows.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{
    Alias, BoolExpr, BoolExprType, CURSOR_OPT_FAST_PLAN, CURSOR_OPT_SCROLL, CmdType, LimitOption,
    LockClauseStrength, Node, NullTest, NullTestType, OnConflictAction, OnConflictExpr, Plan,
    PlannedStmt, Query, RTEKind, RangeTblEntry, RangeTblRef, RowMarkClause, Var,
};
use teseladb_rel_testkit::Unserving;

use crate::info::target::{entry, make_entry};

use super::testing::*;

#[test]
fn a_whole_table_is_read_in_a_row() {
    let mut one = one();
    let query = one.select(all(), Vec::new());
    assert_eq!(
        one.explain(query),
        "SeqScan (0.00..90.00 rows=4000 width=71) [1.1, 1.2, 1.3, 1.4]\n"
    );
}

#[test]
fn a_condition_on_an_index_that_has_all_reads_only_the_index() {
    let mut one = one();
    let (one_more, seven) = (one.value(t::INT8OID, 1i64), one.a_is(7));
    let query =
        one.select(vec![col(2), op(BIG_ADD, t::INT8OID, col(4), one_more)], vec![seven.clone()]);
    assert_eq!(
        one.explain(query),
        "IndexOnlyScan one_a_n cond 96(-3.1, 7) (0.28..5.08 rows=40 width=12) \
         [-3.1, 684(-3.2, 1)]\n"
    );
    let limit = one.value(t::INT8OID, 900i64);
    let query = one.select(vec![col(4)], vec![seven, op(BIG_LT, t::BOOLOID, col(4), limit)]);
    assert_eq!(
        one.explain(query),
        "IndexOnlyScan one_a_n cond 96(-3.1, 7) and 412(-3.2, 900) (0.28..4.34 rows=3 width=8) \
         [-3.2]\n"
    );
}

#[test]
fn an_index_newer_than_the_snapshot_is_not_read_and_the_plan_is_not_kept() {
    let mut one = one();
    let seven = one.a_is(7);
    let query = one.select(vec![col(2)], vec![seven]);
    let read = |one: &mut One| {
        let plan = one.plan(query.clone(), 0).unwrap();
        (one.explain(query.clone()).starts_with("IndexOnlyScan one_a_n"), plan.transient_plan)
    };
    assert_eq!(read(&mut one), (true, false));
    let indexes = one.kit.session.relation(one.table).unwrap().indexes.clone();
    one.kit.session.slot::<Unserving>().0.extend(indexes);
    assert_eq!(read(&mut one), (false, true));
    one.kit.session.slot::<Unserving>().0.clear();
    assert_eq!(read(&mut one), (true, false));
}

#[test]
fn an_order_the_index_has_needs_no_sort() {
    let mut one = one();
    let seven = one.a_is(7);
    let mut query = ordered(one.select(vec![col(2)], vec![seven]), &[(col(4), false)]);
    query.limit_count = Some(one.value(t::INT8OID, 10i64));
    assert_eq!(
        one.explain(query),
        "Limit (0.28..1.46 rows=10 width=12) [-2.1, -2.2]\n  \
         IndexOnlyScan one_a_n cond 96(-3.1, 7) (0.28..4.98 rows=40 width=12) [-3.1, -3.2]\n"
    );
    let query = one.select(vec![col(2)], Vec::new());
    let mut query = ordered(query, &[(col(2), false), (col(4), false)]);
    query.limit_count = Some(one.value(t::INT8OID, 3i64));
    assert_eq!(
        one.explain(query),
        "Limit (0.28..0.38 rows=3 width=12) [-2.1, -2.2]\n  \
         IndexOnlyScan one_a_n cond  (0.28..128.28 rows=4000 width=12) [-3.1, -3.2]\n"
    );
}

#[test]
fn an_order_no_index_has_is_sorted() {
    let mut one = one();
    let query = ordered(one.select(vec![col(1), col(2)], Vec::new()), &[(col(4), false)]);
    assert_eq!(
        one.explain(query),
        "Sort by [3] with [412] (329.32..339.32 rows=4000 width=16) [-2.1, -2.2, -2.3]\n  \
         SeqScan (0.00..90.00 rows=4000 width=16) [1.1, 1.2, 1.4]\n"
    );
    let mut query = ordered(one.select(vec![col(1)], Vec::new()), &[(col(4), true)]);
    query.limit_count = Some(one.value(t::INT8OID, 5i64));
    query.limit_offset = Some(one.value(t::INT8OID, 2i64));
    assert_eq!(
        one.explain(query),
        "Limit (166.15..166.16 rows=5 width=12) [-2.1, -2.2]\n  \
         Sort by [2] with [413] (166.15..176.15 rows=4000 width=12) [-2.1, -2.2]\n    \
         SeqScan (0.00..90.00 rows=4000 width=12) [1.1, 1.4]\n"
    );
}

#[test]
fn a_query_without_from_gives_one_row() {
    let mut one = one();
    let two = one.value(t::INT4OID, 2);
    let query = Query {
        command_type: CmdType::CmdSelect,
        target_list: numbered(vec![op(ADD, t::INT4OID, param(), two)]),
        ..Query::default()
    };
    assert_eq!(one.explain(query), "ResultPlan (0.00..0.01 rows=1 width=4) [551($1, 2)]\n");
}

#[test]
fn a_condition_that_never_holds_reads_nothing() {
    let mut one = one();
    let never = one.value(t::BOOLOID, false);
    let query = one.select(vec![col(1)], vec![never]);
    assert_eq!(one.explain(query), "ResultPlan once false (0.00..0.00 rows=0 width=0) [1.1]\n");
}

#[test]
fn a_condition_without_columns_is_looked_at_once() {
    let mut one = one();
    let limit = one.value(t::INT8OID, 11_000i64);
    let seven = one.value(t::INT4OID, 7);
    let quals = vec![op(EQ, t::BOOLOID, param(), seven), op(BIG_GT, t::BOOLOID, col(4), limit)];
    let query = one.select(vec![col(2)], quals);
    assert_eq!(
        one.explain(query),
        "ResultPlan once 96($1, 7) (0.00..100.00 rows=333 width=4) [-2.2]\n  \
         SeqScan (0.00..100.00 rows=333 width=4) [1.1, 1.2, 1.3, 1.4] filter 413(1.4, 11000)\n"
    );
}

#[test]
fn the_conditions_an_index_does_not_have_are_filtered() {
    let mut one = one();
    one.off("enable_bitmapscan");
    let there = NullTest {
        arg: Some(col(3)),
        nulltesttype: NullTestType::IsNotNull,
        ..NullTest::default()
    };
    let quals = vec![one.a_in(&[7, 8]), there.into()];
    let query = one.select(vec![col(1)], quals);
    assert_eq!(
        one.explain(query.clone()),
        "SeqScan (0.00..100.00 rows=80 width=4) [1.1] filter IsNotNull 1.3 and 1.2 any of a 1007\n"
    );
    one.off("enable_seqscan");
    assert_eq!(
        one.explain(query),
        "IndexScan one_a_n cond -3.1 any of a 1007 (0.28..189.85 rows=80 width=4) [1.1] \
         filter IsNotNull 1.3\n"
    );
    let seven = one.a_is(7);
    let query = one.select(vec![col(3)], vec![seven]);
    assert_eq!(
        one.explain(query),
        "IndexScan one_a_n cond 96(-3.1, 7) (0.28..120.91 rows=40 width=55) [1.3]\n"
    );
}

#[test]
fn either_condition_is_filtered() {
    let mut one = one();
    let three = one.value(t::INT8OID, 3i64);
    let args = vec![one.a_is(7), op(BIG_EQ, t::BOOLOID, col(4), three)];
    let either = BoolExpr { boolop: BoolExprType::OrExpr, args, ..BoolExpr::default() };
    let query = one.select(vec![col(1)], vec![either.into()]);
    assert_eq!(
        one.explain(query),
        "SeqScan (0.00..110.00 rows=41 width=4) [1.1] filter OrExpr(96(1.2, 7), 410(1.4, 3))\n"
    );
}

#[test]
fn a_change_reads_which_rows_to_change() {
    let mut one = one();
    one.off("enable_bitmapscan");
    let (seven, more) = (one.a_is(7), one.value(t::INT4OID, 1));
    let query = one.select(Vec::new(), vec![seven]);
    let update = Query {
        command_type: CmdType::CmdUpdate,
        result_relation: 1,
        target_list: vec![
            make_entry(op(ADD, t::INT4OID, col(2), more), 2, Some("a".into()), false).into(),
        ],
        returning_list: numbered(vec![col(1)]),
        ..query.clone()
    };
    let plan = one.plan(update.clone(), 0).unwrap();
    assert!(plan.has_returning);
    assert!(plan.result_relation_relids.contains(1));
    assert_eq!(plan.relation_oids, vec![Node::OidItem(one.table)]);
    let Some(Node::ModifyTable(modify)) = &plan.plan_tree else { panic!("a change") };
    assert_eq!(modify.update_colnos_lists, vec![Node::List(vec![Node::IntItem(2)])]);
    assert_eq!(modify.result_relations, vec![Node::IntItem(1)]);
    // What it reads starts again with the parameter of the change, which nobody outside sees.
    let epq = modify.epq_param as usize;
    assert!(!modify.plan.all_param.contains(epq));
    assert!(modify.plan.lefttree.as_ref().and_then(Node::plan).unwrap().all_param.contains(epq));
    assert_eq!(
        one.explain(update),
        "ModifyTable CmdUpdate (0.00..100.10 rows=40 width=10) [1.1]\n  \
         SeqScan (0.00..100.10 rows=40 width=10) [551(1.2, 1), 1.-1] filter 96(1.2, 7)\n"
    );
    let delete = Query { command_type: CmdType::CmdDelete, result_relation: 1, ..query };
    assert_eq!(
        one.explain(delete.clone()),
        "ModifyTable CmdDelete (0.00..100.00 rows=0 width=0) []\n  \
         SeqScan (0.00..100.00 rows=40 width=6) [1.-1] filter 96(1.2, 7)\n"
    );
    one.off("enable_seqscan");
    assert_eq!(
        one.explain(delete),
        "ModifyTable CmdDelete (0.28..120.91 rows=0 width=0) []\n  \
         IndexScan one_a_n cond 96(-3.1, 7) (0.28..120.91 rows=40 width=6) [1.-1]\n"
    );
}

#[test]
fn a_change_by_key_goes_by_the_key() {
    let mut one = one();
    let five = one.value(t::INT4OID, 5);
    let query = one.select(Vec::new(), vec![op(EQ, t::BOOLOID, col(1), five)]);
    let delete = Query { command_type: CmdType::CmdDelete, result_relation: 1, ..query };
    let plan = one.explain(delete);
    assert!(plan.contains("IndexScan one_pkey cond 96(-3.1, 5)"), "{plan}");
}

#[test]
fn an_insert_has_every_column() {
    let mut one = one();
    let mut query = one.select(Vec::new(), Vec::new());
    query.jointree = Some(Box::default());
    query.command_type = CmdType::CmdInsert;
    query.result_relation = 1;
    let (id, n) = (one.value(t::INT4OID, 1), one.value(t::INT8OID, 3i64));
    query.target_list = vec![
        make_entry(id, 1, Some("id".into()), false).into(),
        make_entry(n, 4, Some("n".into()), false).into(),
    ];
    query.on_conflict = Some(Box::new(OnConflictExpr {
        action: OnConflictAction::OnconflictNothing,
        ..OnConflictExpr::default()
    }));
    assert_eq!(
        one.explain(query),
        "ModifyTable CmdInsert (0.00..0.01 rows=0 width=0) []\n  \
         ResultPlan (0.00..0.01 rows=1 width=48) [1, null, null, 3]\n"
    );
}

#[test]
fn an_insert_of_several_rows_reads_their_values() {
    let mut one = one();
    let mut query = one.select(Vec::new(), Vec::new());
    query.command_type = CmdType::CmdInsert;
    query.result_relation = 1;
    let mut lists = Vec::new();
    for (id, n) in [(1, 2i64), (3, 4)] {
        lists.push(Node::List(vec![one.value(t::INT4OID, id), one.value(t::INT8OID, n)]));
    }
    let values = RangeTblEntry {
        rtekind: RTEKind::RteValues,
        values_lists: lists,
        coltypes: [t::INT4OID, t::INT8OID].map(Node::OidItem).to_vec(),
        coltypmods: [-1, -1].map(Node::IntItem).to_vec(),
        colcollations: [Oid::INVALID; 2].map(Node::OidItem).to_vec(),
        eref: Some(Box::new(Alias {
            aliasname: Some("*VALUES*".into()),
            colnames: ["column1", "column2"].map(|n| Node::String(n.into())).to_vec(),
        })),
        ..RangeTblEntry::default()
    };
    query.rtable.push(values.into());
    query.jointree.as_mut().unwrap().fromlist = vec![RangeTblRef { rtindex: 2 }.into()];
    let var = |varattno, vartype| {
        Var { varno: 2, varattno, vartype, vartypmod: -1, ..Var::default() }.into()
    };
    query.target_list = vec![
        make_entry(var(1, t::INT4OID), 1, Some("id".into()), false).into(),
        make_entry(var(2, t::INT8OID), 4, Some("n".into()), false).into(),
    ];
    assert_eq!(
        one.explain(query),
        "ModifyTable CmdInsert (0.00..0.03 rows=0 width=0) []\n  \
         ValuesScan (0.00..0.03 rows=2 width=48) [2.1, null, null, 2.2]\n"
    );
}

#[test]
fn rows_are_locked_after_they_are_read() {
    let mut one = one();
    one.off("enable_bitmapscan");
    let seven = one.a_is(7);
    let mut query = one.select(all(), vec![seven]);
    let mark = RowMarkClause {
        rti: 1,
        strength: LockClauseStrength::LcsForupdate,
        ..RowMarkClause::default()
    };
    query.row_marks = vec![mark.into()];
    query.has_for_update = true;
    let plan = one.plan(query.clone(), 0).unwrap();
    assert!(plan.row_mark_relids.contains(1));
    // The node that locks finds the place of a row by its name in the rows it reads.
    let mut at = plan.plan_tree.as_ref();
    for _ in 0..2 {
        let node = at.and_then(Node::plan).unwrap();
        let place = node.targetlist.last().and_then(entry).unwrap();
        assert_eq!((place.resname.as_deref(), place.resjunk), (Some("ctid1"), true));
        at = node.lefttree.as_ref();
    }
    assert_eq!(
        one.explain(query),
        "LockRows (0.00..100.40 rows=40 width=77) [-2.1, -2.2, -2.3, -2.4, -2.5]\n  \
         SeqScan (0.00..100.00 rows=40 width=77) [1.1, 1.2, 1.3, 1.4, 1.-1] filter 96(1.2, 7)\n"
    );
}

#[test]
fn a_cursor_wants_the_first_rows_soon() {
    let mut one = one();
    let query = ordered(one.select(all(), Vec::new()), &[(col(2), false), (col(4), false)]);
    assert_eq!(
        one.explain(query.clone()),
        "IndexScan one_a_n cond  (0.28..328.19 rows=4000 width=71) [1.1, 1.2, 1.3, 1.4]\n"
    );
    // With the rows in more pages all of them come sooner from a sort, and the first ones from the index.
    one.kit.sized(one.table, 500, 4000.0);
    let first = |plan: &PlannedStmt| plan.plan_tree.as_ref().map(Node::tag);
    let sorted = one.plan(query.clone(), 0).unwrap();
    let soon = one.plan(query, CURSOR_OPT_FAST_PLAN).unwrap();
    assert_eq!(first(&sorted), Some("Sort"));
    assert_eq!(first(&soon), Some("IndexScan"));
}

#[test]
fn a_cursor_that_goes_back_keeps_what_cannot_be_read_again() {
    let mut one = one();
    let table = one.select(vec![col(1)], Vec::new());
    let row = Query {
        command_type: CmdType::CmdSelect,
        target_list: numbered(vec![param()]),
        ..Query::default()
    };
    for (query, tag) in [(table, "SeqScan"), (row, "Material")] {
        let plan = one.plan(query, CURSOR_OPT_SCROLL).unwrap();
        assert_eq!(plan.plan_tree.as_ref().map(Node::tag), Some(tag));
    }
}

#[test]
fn a_limit_with_ties_knows_what_a_tie_is() {
    let mut one = one();
    let mut query = ordered(one.select(all(), Vec::new()), &[(col(2), false)]);
    query.limit_count = Some(one.value(t::INT8OID, 3i64));
    query.limit_option = LimitOption::LimitOptionWithTies;
    let plan = one.plan(query, 0).unwrap();
    let Some(Node::Limit(limit)) = &plan.plan_tree else { panic!("a limit") };
    assert_eq!((limit.uniq_num_cols, &limit.uniq_col_idx[..]), (1, &[2i16][..]));
    assert_eq!(limit.uniq_operators, vec![EQ]);
}

#[test]
fn a_parameter_that_is_known_is_a_constant() {
    let mut one = one();
    let query = one.select(vec![col(4)], vec![op(EQ, t::BOOLOID, col(2), param())]);
    let params: Params = vec![(t::INT4OID, Some(7.into()))].into();
    let known = crate::plan(&mut one.kit.session, query.clone(), 0, Some(params)).unwrap();
    let rows = |plan: &PlannedStmt| {
        plan.plan_tree.as_ref().and_then(Node::plan).map(|p: &Plan| p.plan_rows)
    };
    assert_eq!(rows(&known), Some(40.0));
    let unknown = one.plan(query, 0).unwrap();
    assert_eq!(rows(&unknown), Some(40.0));
}

#[test]
fn two_tables_without_conditions_are_paired_whole() {
    let mut one = one();
    let mut join = one.select(vec![col(1)], Vec::new());
    let from = &mut join.jointree.as_mut().unwrap().fromlist;
    from.push(RangeTblRef { rtindex: 2 }.into());
    join.rtable.push(join.rtable[0].clone());
    let plan = one.plan(join, 0).unwrap();
    let Some(Node::NestLoop(nest)) = &plan.plan_tree else { panic!("a nested loop") };
    let sides = (&nest.join.plan.lefttree, &nest.join.plan.righttree);
    assert_eq!(sides.0.as_ref().map(Node::tag), Some("SeqScan"));
    assert_eq!(sides.1.as_ref().map(Node::tag), Some("Material"));
}

/// What the reference says of `select * from news where a = 7` in a trigger over 300 rows.
#[test]
fn the_rows_a_statement_changed_are_read_from_their_store() {
    let mut one = one();
    let seven = one.a_is(7);
    let mut query = one.select(vec![col(2)], vec![seven]);
    let mut named = |rows| {
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteNamedtuplestore,
            relid: one.table,
            coltypes: [t::INT4OID, t::INT4OID].map(Node::OidItem).to_vec(),
            coltypmods: vec![Node::IntItem(-1); 2],
            colcollations: vec![Node::OidItem(Oid::INVALID); 2],
            eref: Some(Box::new(Alias {
                aliasname: Some("news".into()),
                colnames: ["id", "a"].map(|n| Node::String(n.into())).to_vec(),
            })),
            enrname: Some("news".into()),
            enrtuples: rows,
            ..RangeTblEntry::default()
        };
        query.rtable = vec![entry.into()];
        let plan = one.plan(query.clone(), 0).unwrap();
        let Some(Node::NamedTuplestoreScan(scan)) = plan.plan_tree else { panic!("a scan") };
        assert_eq!(scan.enrname.as_deref(), Some("news"));
        assert_eq!(scan.scan.scanrelid, 1);
        (scan.scan.plan.plan_rows, scan.scan.plan.startup_cost, scan.scan.plan.total_cost)
    };
    assert_eq!(named(300.0), (2.0, 0.0, 6.75));
    // Nobody said how many there are.
    assert_eq!(named(-1.0), (5.0, 0.0, 22.5));
}
