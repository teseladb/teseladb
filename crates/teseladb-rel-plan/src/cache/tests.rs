use std::slice::from_ref;

use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_catalog::namespace::create;
use teseladb_rel_catalog::syscache::RelCatalog;
use teseladb_rel_core::Services;
use teseladb_rel_nodes::{
    BitmapAnd, BitmapHeapScan, BitmapIndexScan, CommonTableExpr, DeallocateStmt, ExplainStmt,
    IndexOnlyScan, IndexScan, NestLoop, Query, RTEKind, RangeTblEntry, ResultPlan, Scan, SubLink,
    TargetEntry,
};
use teseladb_rel_testkit::{Kit, TableLocks};

use super::*;

const ANA: Oid = Oid(20_100);

/// A session over the initial catalogs.
fn whole() -> Kit {
    let initial = initial().unwrap();
    let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let catalog = Rc::new(RelCatalog::new(&initial, versions).unwrap());
    Kit::with_catalogs(&[], initial.tables, |services| Services { catalog, ..services })
}

fn stmt(cost: f64, relations: usize) -> Rc<PlannedStmt> {
    let mut result = ResultPlan::default();
    result.plan.total_cost = cost;
    let table = RangeTblEntry { rtekind: RTEKind::RteRelation, ..RangeTblEntry::default() };
    Rc::new(PlannedStmt {
        command_type: CmdType::CmdSelect,
        plan_tree: Some(result.into()),
        rtable: vec![table.into(); relations],
        ..PlannedStmt::default()
    })
}

fn utility() -> Rc<PlannedStmt> {
    Rc::new(PlannedStmt { command_type: CmdType::CmdUtility, ..PlannedStmt::default() })
}

#[test]
fn a_statement_is_planned_five_times_for_its_values_and_then_the_cheapest_wins() {
    let kit = Kit::new(&[]);
    let s = &kit.session;
    let (cheap, dear) = (Choice::new(0), Choice::new(0));
    for choice in [&cheap, &dear] {
        for _ in 0..5 {
            assert!(choice.is_custom(s, true, true));
            choice.used_custom(s, &[stmt(10.0, 1), utility()]);
        }
        // Without a cost, the one for any value is tried.
        assert!(!choice.is_custom(s, true, true));
    }
    // Planning one relation costs 5: 15 is the mean of those for the values, and the same is not better.
    cheap.made_generic(&[stmt(14.99, 1)]);
    assert!(!cheap.is_custom(s, true, true));
    cheap.used_generic();
    dear.made_generic(&[stmt(15.0, 1), utility()]);
    assert!(dear.is_custom(s, true, true));
    assert_eq!((cheap.uses(), dear.uses()), ((1, 5), (0, 5)));
}

#[test]
fn the_setting_says_more_than_the_options_and_these_more_than_the_cost() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let (generic, custom) =
        (Choice::new(CURSOR_OPT_GENERIC_PLAN), Choice::new(CURSOR_OPT_CUSTOM_PLAN));
    (0..6).for_each(|_| custom.used_custom(s, &[stmt(10.0, 1)]));
    assert!(!generic.is_custom(s, true, true) && custom.is_custom(s, true, true));
    assert!(!custom.is_custom(s, false, true) && !custom.is_custom(s, true, false));
    s.guc.set("plan_cache_mode", "force_custom_plan");
    assert!(generic.is_custom(s, true, true) && !generic.is_custom(s, false, true));
    s.guc.set("plan_cache_mode", "force_generic_plan");
    assert!(!custom.is_custom(s, true, true));
    s.guc.set("plan_cache_mode", "auto");
    assert!(custom.is_custom(s, true, true));
}

#[test]
fn what_was_worked_out_is_good_until_the_schema_or_the_path_change() {
    let mut kit = whole();
    let s = &mut kit.session;
    let owner = s.user;
    let a = create(s, "a", owner).unwrap();
    increment(s).unwrap();
    s.guc.set("search_path", "a, public");
    let stamp = Stamp::now(s).unwrap();
    assert!(stamp.is_current(s, true).unwrap());
    // A setting that is not the path, the same path written in another way and one with a schema that is not there.
    s.guc.set("work_mem", "1MB");
    assert!(stamp.is_current(s, true).unwrap());
    s.guc.set("search_path", "nothing, \"a\",public");
    assert!(stamp.is_current(s, true).unwrap());
    s.guc.set("search_path", "public, a");
    assert!(!stamp.is_current(s, true).unwrap());
    s.guc.set("search_path", "a, public");
    assert!(stamp.is_current(s, true).unwrap());
    s.slot::<PlanResets>().0 += 1;
    assert!(!stamp.is_current(s, true).unwrap());
    let stamp = Stamp::now(s).unwrap();
    assert!(stamp.is_current(s, true).unwrap() && a.is_valid());
    create(s, "b", owner).unwrap();
    increment(s).unwrap();
    assert!(!stamp.is_current(s, false).unwrap());
}

#[test]
fn another_role_makes_it_again_when_its_path_or_its_rows_are_others() {
    let mut kit = whole();
    let s = &mut kit.session;
    let role =
        PgAuthid { oid: ANA, rolname: "ana".to_owned(), rolsuper: true, ..Default::default() };
    s.catalog().insert(s, PgAuthid::CATALOG, role.row()).unwrap();
    increment(s).unwrap();
    let owner = s.user;
    let stamp = Stamp::now(s).unwrap();
    s.user = ANA;
    // Neither role has a schema with its name.
    assert!(stamp.is_current(s, false).unwrap() && !stamp.is_current(s, true).unwrap());
    s.user = owner;
    s.guc.set("row_security", "off");
    assert!(stamp.is_current(s, false).unwrap() && !stamp.is_current(s, true).unwrap());
    // With `"$user"` in the path, the schema of a role is only in its own.
    create(s, "ana", ANA).unwrap();
    increment(s).unwrap();
    let stamp = Stamp::now(s).unwrap();
    s.user = ANA;
    assert!(!stamp.is_current(s, false).unwrap());
    s.user = owner;
    assert!(stamp.is_current(s, false).unwrap());
}

#[test]
fn a_kept_plan_may_be_of_a_role_of_a_transaction_or_of_no_table() {
    let own = Rc::new(PlannedStmt { depends_on_role: true, ..(*stmt(1.0, 0)).clone() });
    let passing = Rc::new(PlannedStmt { transient_plan: true, ..(*stmt(1.0, 0)).clone() });
    let any = [stmt(1.0, 0), utility()];
    assert!(is_for_role(&any, ANA, Oid(10)) && is_for_role(from_ref(&own), ANA, ANA));
    assert!(!is_for_role(from_ref(&own), ANA, Oid(10)));
    assert!(is_transient(from_ref(&passing)) && !is_transient(&any));
    assert!(is_simple(&any[..1]));
    for other in [own, passing, stmt(1.0, 1), utility()] {
        assert!(!is_simple(&[stmt(1.0, 0), other]));
    }
}

fn from(entries: Vec<RangeTblEntry>) -> Query {
    Query { rtable: entries.into_iter().map(Into::into).collect(), ..Query::default() }
}

fn table(oid: u32, mode: i32) -> RangeTblEntry {
    RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: Oid(oid),
        rellockmode: mode,
        ..RangeTblEntry::default()
    }
}

#[test]
fn the_locks_of_the_queries_are_those_of_every_table_they_have() {
    // A view, whose subquery has its own table, and a subquery that is not of one.
    let view = RangeTblEntry {
        rtekind: RTEKind::RteSubquery,
        subquery: Some(Box::new(from(vec![table(2, 1)]))),
        ..table(1, 1)
    };
    let below = RangeTblEntry { relid: Oid(0), subquery: view.subquery.clone(), ..view.clone() };
    let values = RangeTblEntry { rtekind: RTEKind::RteValues, ..table(9, 1) };
    let with = CommonTableExpr {
        ctequery: Some(from(vec![table(4, 3)]).into()),
        ..CommonTableExpr::default()
    };
    let deeper = Query { has_sub_links: true, ..from(vec![table(5, 2)]) };
    let link = |query: Query| SubLink { subselect: Some(query.into()), ..SubLink::default() };
    let target = |node: Node| TargetEntry { expr: Some(node), ..TargetEntry::default() };
    let deeper =
        Query { target_list: vec![target(link(from(vec![table(6, 1)])).into()).into()], ..deeper };
    let query = Query {
        cte_list: vec![with.into()],
        target_list: vec![target(link(deeper).into()).into()],
        has_sub_links: true,
        ..from(vec![table(3, 3), view, below, values])
    };
    let all = [(3, 3), (1, 1), (2, 1), (2, 1), (4, 3), (5, 2), (6, 1)].map(|(t, m)| (Oid(t), m));
    assert_eq!(locks::of_queries(from_ref(&query)), all);
    // A command has those of its query, and another one has none.
    let explain = ExplainStmt { query: Some(query.into()), ..ExplainStmt::default() };
    let command = |node: Node| Query {
        command_type: CmdType::CmdUtility,
        utility_stmt: Some(node),
        ..Query::default()
    };
    assert_eq!(locks::of_queries(&[command(explain.into())]), all);
    assert!(locks::of_queries(&[command(DeallocateStmt::default().into())]).is_empty());
}

#[test]
fn the_locks_of_a_plan_are_those_of_its_indexes_too() {
    let scan = |table: u32| Scan { scanrelid: table, ..Scan::default() };
    let below = |indexid: u32| BitmapIndexScan {
        scan: scan(2),
        indexid: Oid(indexid),
        ..BitmapIndexScan::default()
    };
    let both = BitmapAnd {
        bitmapplans: vec![below(20).into(), below(21).into(), below(20).into()],
        ..BitmapAnd::default()
    };
    let mut heap = BitmapHeapScan { scan: scan(2), ..BitmapHeapScan::default() };
    heap.scan.plan.lefttree = Some(both.into());
    let one = IndexScan { scan: scan(1), indexid: Oid(10), ..IndexScan::default() };
    let mut join = NestLoop::default();
    join.join.plan.lefttree = Some(one.into());
    join.join.plan.righttree = Some(heap.into());
    let alone = IndexOnlyScan { scan: scan(1), indexid: Oid(11), ..IndexOnlyScan::default() };
    let plan = Rc::new(PlannedStmt {
        rtable: vec![table(1, 1).into(), table(2, 3).into()],
        plan_tree: Some(join.into()),
        subplans: vec![alone.into()],
        ..PlannedStmt::default()
    });
    let all = [(1, 1), (2, 3), (10, 1), (20, 3), (21, 3), (11, 1)].map(|(t, m)| (Oid(t), m));
    assert_eq!(locks::of_plans(&[plan]), all);
}

#[test]
fn a_plan_that_is_not_good_any_more_keeps_no_lock() {
    let mut kit = whole();
    let s = &mut kit.session;
    let plan = Rc::new(PlannedStmt {
        rtable: vec![table(1, 1).into(), table(2, 3).into()],
        ..PlannedStmt::default()
    });
    let locks = locks::of_plans(&[plan, utility()]);
    assert_eq!(locks, [(Oid(1), 1), (Oid(2), 3)]);
    let stamp = Stamp::now(s).unwrap();
    assert!(locks::hold(s, &locks, &stamp, false).unwrap());
    assert_eq!(s.slot::<TableLocks>().held, locks);
    s.slot::<TableLocks>().held.clear();
    let owner = s.user;
    create(s, "a", owner).unwrap();
    increment(s).unwrap();
    assert!(!locks::hold(s, &locks, &stamp, false).unwrap());
    assert!(s.slot::<TableLocks>().held.is_empty());
    // With no table there is nothing to wait for.
    assert!(locks::hold(s, &[], &stamp, false).unwrap());
}
