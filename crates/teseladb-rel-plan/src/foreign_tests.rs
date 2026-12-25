//! The plans of a wrapper that reads half of each table and can do everything in its place.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::{pg_class, pg_trigger, pg_type as t};
use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{Oid, Relation, Row, SqlResult};
use teseladb_rel_nodes::{
    Alias, CmdType, ForeignScan, FromExpr, JoinType, ModifyTable, Node, Param, ParamKind, Query,
    RTEKind, RTEPermissionInfo, RangeTblEntry, RangeTblRef, Scan, SetOperation, SetOperationStmt,
    SubLink, SubLinkType, Var,
};

use crate::foreign::{
    ForeignCosts, ForeignJoin, ForeignPath, ForeignPlanCall, ForeignPlanner, ForeignPlanners,
    UpperExtra, foreign_path, has_transition_tables,
};
use crate::info::path::{Path, PathKind};
use crate::info::rel::UpperRel;
use crate::info::target::make_entry;
use crate::info::{Planner, RelId, Relids, RootId};
use crate::path::make::offer_in;
use crate::plan::testing::*;
use crate::util::restrict::extract_actual_clauses;

const SERVER: Oid = Oid(70_000);

#[derive(Default)]
struct Half {
    /// Whether joins and the steps above are offered too.
    whole: Cell<bool>,
    /// Whether an update is made there at once.
    direct: Cell<bool>,
    /// Whether its rows can be asked for before they are needed.
    early: Cell<bool>,
    /// The joins it was asked for.
    joins: RefCell<Vec<JoinType>>,
}

fn costs(rows: f64, total_cost: f64) -> ForeignCosts {
    ForeignCosts { rows, total_cost, ..ForeignCosts::default() }
}

impl ForeignPlanner for Half {
    fn size(&self, p: &mut Planner<'_>, _: RootId, rel: RelId, _: Oid) -> SqlResult<()> {
        p.st[rel].rows = p.st[rel].tuples / 2.0;
        p.st[rel].wrapper.as_mut().unwrap().private = Some(Rc::new(7i32));
        Ok(())
    }

    fn paths(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, _: Oid) -> SqlResult<()> {
        let private = p.st[rel].wrapper.as_ref().unwrap().private.clone().unwrap();
        assert_eq!(private.downcast_ref::<i32>(), Some(&7));
        let costs = costs(p.st[rel].rows, 50.0);
        let kept = ForeignPath::default();
        let path = foreign_path(p, root, rel, None, costs, &Relids::new(), kept)?;
        offer_in(p.st, rel, path);
        Ok(())
    }

    fn plan(
        &self,
        p: &mut Planner<'_>,
        _: RootId,
        call: ForeignPlanCall<'_>,
    ) -> SqlResult<ForeignScan> {
        let mut scan = Scan {
            scanrelid: call.table.map_or(0, |_| p.st[call.rel].relid as u32),
            ..Scan::default()
        };
        scan.plan.qual = extract_actual_clauses(p.st, &call.clauses, false);
        let mut node = ForeignScan { ..ForeignScan::default() };
        if call.table.is_none() {
            let exprs = call.path.target.exprs.iter().cloned().enumerate();
            node.fdw_scan_tlist =
                exprs.map(|(i, e)| make_entry(e, i + 1, None, false).into()).collect();
        }
        scan.plan.targetlist = call.tlist;
        node.scan = scan;
        Ok(node)
    }

    fn can_be_async(&self, _: &Planner<'_>, path: &Path) -> bool {
        assert!(matches!(path.kind, PathKind::Foreign(_)));
        self.early.get()
    }

    fn join_paths(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        join: &ForeignJoin<'_>,
    ) -> SqlResult<()> {
        self.joins.borrow_mut().push(join.jointype);
        if !self.whole.get() || join.jointype != JoinType::JoinInner {
            return Ok(());
        }
        let costs = costs(p.st[join.joinrel].rows, 1.0);
        let kept =
            ForeignPath { restrictinfo: join.restrictlist.to_vec(), ..ForeignPath::default() };
        let path = foreign_path(p, root, join.joinrel, None, costs, &Relids::new(), kept)?;
        offer_in(p.st, join.joinrel, path);
        Ok(())
    }

    fn upper_paths(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        stage: UpperRel,
        (_, output): (RelId, RelId),
        extra: &UpperExtra,
    ) -> SqlResult<()> {
        if self.whole.get() && stage == UpperRel::GroupAgg {
            assert!(matches!(extra, UpperExtra::Group(having) if having.is_empty()));
            for step in [UpperRel::GroupAgg, UpperRel::Ordered, UpperRel::Final] {
                let target = p.st[root].upper_targets[step as usize].as_ref();
                assert_eq!(target.map(|t| t.exprs.len()), Some(1));
            }
            let (none, kept) = (Relids::new(), ForeignPath::default());
            let path = foreign_path(p, root, output, None, costs(1.0, 2.0), &none, kept)?;
            offer_in(p.st, output, path);
        }
        Ok(())
    }

    fn row_identity(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        varno: i32,
        _: &teseladb_rel_core::Relation,
    ) -> SqlResult<Vec<(Node, String)>> {
        let var = Var { varno, varattno: -1, vartype: t::TIDOID, vartypmod: -1, ..Var::default() };
        Ok(vec![(var.into(), "ctid".into())])
    }

    fn modify(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _: &ModifyTable,
        (rti, at): (i32, usize),
    ) -> SqlResult<Vec<Node>> {
        Ok(vec![Node::IntItem(rti), Node::IntItem(at as i32)])
    }

    fn modify_there(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _: &mut ModifyTable,
        _: (i32, usize),
    ) -> SqlResult<bool> {
        Ok(self.direct.get())
    }
}

fn far() -> (One, Rc<Half>) {
    let mut one = one();
    let table = one.kit.table("far", &COLUMNS, &[]);
    one.kit.sized(table, 50, 4000.0);
    one.kit.foreign(table, SERVER);
    one.table = table;
    let half = Rc::new(Half::default());
    one.kit.session.slot::<ForeignPlanners>().add("boolin", half.clone());
    (one, half)
}

/// A query over the foreign table instead of one of here.
fn over(mut query: Query) -> Query {
    for node in &mut query.rtable {
        let Node::RangeTblEntry(rte) = node else { continue };
        rte.relkind = teseladb_rel_core::ids::pg_class::RELKIND_FOREIGN_TABLE;
        rte.inh = false;
    }
    query
}

fn of(mut node: Node, varno: i32) -> Node {
    if let Node::Var(v) = &mut node {
        (v.varno, v.varnosyn) = (varno, varno as u32);
    }
    node
}

#[test]
fn a_foreign_table_is_read_by_its_wrapper() {
    let (mut one, _) = far();
    let seven = one.a_is(7);
    let query = over(one.select(vec![col(4)], vec![seven]));
    assert_eq!(
        one.explain(query),
        "ForeignScan (0.00..50.00 rows=2000 width=8) [1.4] filter 96(1.2, 7)\n"
    );
    let query = over(one.select(vec![of(col(1), 1)], vec![]));
    let plan = one.plan(query, 0).unwrap();
    let Some(Node::ForeignScan(scan)) = &plan.plan_tree else { panic!("another node") };
    assert_eq!(scan.fs_server, SERVER);
    assert_eq!(scan.fs_relids, Relids::singleton(1));
    assert!(!scan.fs_system_col);
}

#[test]
fn a_trigger_that_reads_the_rows_of_a_statement_is_seen() {
    let mut one = one();
    let s = &mut one.kit.session;
    let update = (pg_trigger::TRIGGER_TYPE_UPDATE | pg_trigger::TRIGGER_TYPE_AFTER) as i16;
    let trigger = PgTrigger {
        oid: Oid(70_001),
        tgrelid: one.table,
        tgname: "seen".into(),
        tgtype: update,
        tgoldtable: Some("before".into()),
        ..PgTrigger::default()
    };
    s.catalog().insert(s, PgTrigger::CATALOG, trigger.row()).unwrap();
    let table = s.relation(one.table).unwrap();
    // Nobody looks for the triggers of a table that says it has none.
    assert!(!has_transition_tables(s, &table, TriggerOp::Update).unwrap());
    let with = |row: Row| row.with(pg_class::RELHASTRIGGERS, Some(true.into()));
    let table = Relation { row: Rc::new(with((*table.row).clone())), ..(*table).clone() };
    let ops = [TriggerOp::Insert, TriggerOp::Update, TriggerOp::Delete];
    let seen = ops.map(|op| has_transition_tables(s, &table, op).unwrap());
    assert_eq!(seen, [false, true, false]);
    let there = Relation { kind: pg_class::RELKIND_FOREIGN_TABLE, ..table };
    assert!(!has_transition_tables(s, &there, TriggerOp::Update).unwrap());
}

#[test]
fn a_join_and_its_aggregates_can_be_done_there() {
    let (mut one, half) = far();
    let query = |one: &One| {
        let mut query = one.select(vec![col(1)], vec![]);
        let second = query.rtable[0].clone();
        query.rtable.push(second);
        let info = RTEPermissionInfo { relid: one.table, ..RTEPermissionInfo::default() };
        query.rteperminfos.push(info.into());
        if let Node::RangeTblEntry(rte) = &mut query.rtable[1] {
            rte.perminfoindex = 2;
        }
        query.jointree = Some(Box::new(FromExpr {
            fromlist: vec![RangeTblRef { rtindex: 1 }.into(), RangeTblRef { rtindex: 2 }.into()],
            quals: Some(op(EQ, t::BOOLOID, col(1), of(col(1), 2))),
        }));
        over(query)
    };
    let here = query(&one);
    assert!(!one.explain(here).starts_with("ForeignScan"));
    half.whole.set(true);
    let there = query(&one);
    let plan = one.plan(there, 0).unwrap();
    let Some(Node::ForeignScan(scan)) = &plan.plan_tree else { panic!("another node") };
    assert_eq!((scan.scan.scanrelid, scan.fs_server), (0, SERVER));
    assert_eq!(scan.fs_base_relids, [1, 2].into_iter().collect());
    // What it gives are the columns of its own list.
    assert_eq!(show_first(&scan.scan.plan.targetlist), "-3.1");
    assert_eq!(show_first(&scan.fdw_scan_tlist), "1.1");
}

#[test]
fn a_wrapper_knows_of_the_side_that_has_to_have_no_repeated_rows() {
    let (mut one, half) = far();
    half.whole.set(true);
    let given = Param {
        paramkind: ParamKind::ParamSublink,
        paramid: 1,
        paramtype: t::INT4OID,
        paramtypmod: -1,
        ..Param::default()
    };
    let link = SubLink {
        sub_link_type: SubLinkType::AnySublink,
        testexpr: Some(op(EQ, t::BOOLOID, col(2), given.into())),
        subselect: Some(Node::Query(Box::new(over(one.select(vec![col(2)], vec![]))))),
        ..SubLink::default()
    };
    let mut query = over(one.select(vec![col(1)], vec![Node::SubLink(Box::new(link))]));
    query.has_sub_links = true;
    let plan = one.explain(query);
    let asked = half.joins.borrow();
    for kind in [JoinType::JoinSemi, JoinType::JoinUniqueInner, JoinType::JoinUniqueOuter] {
        assert!(asked.contains(&kind), "{asked:?}");
    }
    // As an inner join it would be done there, with the rows that are repeated.
    assert!(!asked.contains(&JoinType::JoinInner), "{asked:?}");
    assert!(!plan.starts_with("ForeignScan"), "{plan}");
}

fn show_first(list: &[Node]) -> String {
    let Some(Node::TargetEntry(e)) = list.first() else { panic!("a column") };
    show(e.expr.as_ref().unwrap())
}

#[test]
fn the_groups_can_be_made_there() {
    let (mut one, half) = far();
    half.whole.set(true);
    let mut query = over(one.select(vec![col(2)], vec![]));
    let Node::TargetEntry(e) = &mut query.target_list[0] else { panic!("a column") };
    e.ressortgroupref = 1;
    query.group_clause = vec![
        teseladb_rel_nodes::SortGroupClause {
            tle_sort_group_ref: 1,
            eqop: EQ,
            sortop: Oid(97),
            hashable: true,
            ..Default::default()
        }
        .into(),
    ];
    assert_eq!(one.explain(query), "ForeignScan (0.00..2.00 rows=1 width=4) [-3.1]\n");
}

#[test]
fn a_change_takes_the_old_row_and_what_the_wrapper_keeps() {
    let (mut one, half) = far();
    let update = |one: &mut One| {
        let (two, seven) = (one.value(t::INT4OID, 2), one.a_is(7));
        let mut query = over(one.select(vec![two], vec![seven]));
        let Node::TargetEntry(e) = &mut query.target_list[0] else { panic!("a column") };
        e.resno = 2;
        (query.command_type, query.result_relation) = (CmdType::CmdUpdate, 1);
        one.plan(query, 0).unwrap()
    };
    let plan = update(&mut one);
    let Some(Node::ModifyTable(node)) = &plan.plan_tree else { panic!("another node") };
    assert_eq!(node.fdw_priv_lists, [Node::List(vec![Node::IntItem(1), Node::IntItem(0)])]);
    assert!(node.fdw_direct_modify_plans.is_empty());
    let below = node.plan.lefttree.as_ref().unwrap().plan().unwrap();
    let names: Vec<_> = below
        .targetlist
        .iter()
        .filter_map(crate::info::target::entry)
        .filter(|e| e.resjunk)
        .map(|e| e.resname.clone().unwrap())
        .collect();
    assert_eq!(names, ["ctid", "wholerow"]);
    half.direct.set(true);
    let plan = update(&mut one);
    let Some(Node::ModifyTable(node)) = &plan.plan_tree else { panic!("another node") };
    assert_eq!(node.fdw_direct_modify_plans, Relids::singleton(0));
    assert_eq!(node.fdw_priv_lists, [Node::List(Vec::new())]);
}

#[test]
fn a_table_of_here_is_not_done_there_with_a_foreign_one() {
    let (mut one, half) = far();
    half.whole.set(true);
    let local = one.kit.table("near", &COLUMNS, &[]);
    one.kit.sized(local, 50, 4000.0);
    let mut query = over(one.select(vec![col(1)], vec![]));
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: local,
        relkind: teseladb_rel_core::ids::pg_class::RELKIND_RELATION,
        perminfoindex: 1,
        ..RangeTblEntry::default()
    };
    query.rtable.push(entry.into());
    query.rteperminfos.push(RTEPermissionInfo { relid: local, ..Default::default() }.into());
    if let Node::RangeTblEntry(rte) = &mut query.rtable[1] {
        rte.perminfoindex = 2;
    }
    let from = query.jointree.as_mut().unwrap();
    from.fromlist.push(RangeTblRef { rtindex: 2 }.into());
    let plan = one.plan(query, 0).unwrap();
    assert!(!matches!(plan.plan_tree, Some(Node::ForeignScan(_))));
}

#[test]
fn the_rows_of_several_tables_are_asked_for_at_once() {
    let (mut one, half) = far();
    let plan = |one: &mut One| {
        let mut query = over(one.select(vec![col(1)], vec![]));
        let part = RangeTblEntry {
            rtekind: RTEKind::RteSubquery,
            subquery: Some(Box::new(query.clone())),
            eref: Some(Box::new(Alias {
                aliasname: None,
                colnames: vec![Node::String("a".into())],
            })),
            ..RangeTblEntry::default()
        };
        query.rtable = vec![part.clone().into(), part.into()];
        query.rteperminfos = Vec::new();
        query.jointree = Some(Box::default());
        let side = |rtindex| Some(RangeTblRef { rtindex }.into());
        let all = SetOperationStmt {
            op: SetOperation::SetopUnion,
            all: true,
            larg: side(1),
            rarg: side(2),
            col_types: vec![Node::OidItem(t::INT4OID)],
            col_typmods: vec![Node::IntItem(-1)],
            col_collations: vec![Node::OidItem(Oid::INVALID)],
            ..SetOperationStmt::default()
        };
        query.set_operations = Some(all.into());
        let plan = one.plan(query, 0).unwrap();
        let Some(Node::Append(append)) = plan.plan_tree else { panic!("another node") };
        let early = append.appendplans.iter().filter_map(Node::plan).filter(|n| n.async_capable);
        assert_eq!(early.count(), append.nasyncplans as usize);
        append.nasyncplans
    };
    assert_eq!(plan(&mut one), 0);
    half.early.set(true);
    assert_eq!(plan(&mut one), 2);
    one.kit.session.guc.set("enable_async_append", "off");
    assert_eq!(plan(&mut one), 0);
}
