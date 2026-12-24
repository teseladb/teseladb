use std::slice::from_ref;

use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_catalog::namespace::create;
use teseladb_rel_catalog::syscache::RelCatalog;
use teseladb_rel_core::Services;
use teseladb_rel_nodes::{RTEKind, RangeTblEntry, ResultPlan};
use teseladb_rel_testkit::Kit;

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
