use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgClass, PgRewrite};
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::table_use::{TablesInUse, ViewMaintenance};
use teseladb_rel_core::{Attribute, CacheId, Datum, Oid, Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, RangeVar, RefreshMatViewStmt, from_text, to_text};

use super::refresh;
use crate::double::shell::{Shell, compare};
use crate::double::views::{Ran, analyzed};
use crate::links::Links;
use crate::tables::open;

#[test]
fn the_relations_made_from_a_query_answer_as_the_reference() {
    compare(include_str!("matview.txt"));
}

/// A shell with a materialized view of a role, in a transaction.
fn with_view() -> Shell {
    let mut shell = Shell::new();
    for text in [
        "create role alice superuser",
        "set role alice",
        "create table t (a int, b int)",
        "insert into t values (1, 10), (2, 20)",
        "create materialized view m as select a, b from t",
        "create unique index i on m (a)",
        "set role ref",
    ] {
        let said = shell.run(text);
        assert!(!said.iter().any(|l| l.contains("ERROR")), "{text}: {said:?}");
    }
    let s = &mut shell.kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
    s.slot::<Ran>().0.clear();
    shell
}

fn view(s: &mut Session) -> Oid {
    let name = RangeVar { relname: Some("m".to_owned()), ..RangeVar::default() };
    open(s, &name, 1).unwrap().oid
}

fn again(s: &mut Session, concurrent: bool) -> SqlResult<()> {
    let relation = RangeVar { relname: Some("m".to_owned()), ..RangeVar::default() };
    let relation = Some(Box::new(relation));
    refresh(s, &RefreshMatViewStmt { concurrent, skip_data: false, relation }).map(|_| ())
}

#[test]
fn an_index_whose_condition_is_always_met_has_all_the_rows() {
    let mut shell = with_view();
    let tag = ["=> TAG\tREFRESH MATERIALIZED VIEW"];
    shell.kit.session.txn().commit(&mut shell.kit.session).unwrap();
    for (view, index, serves) in [("m1", "where 1 = 1", true), ("m2", "where a > 0", false)] {
        for text in [
            format!("create materialized view {view} as select a, b from t"),
            format!("create unique index {view}_a on {view} (a) {index}"),
        ] {
            let said = shell.run(&text);
            assert!(!said.iter().any(|l| l.contains("ERROR")), "{text}: {said:?}");
        }
        let said = shell.run(&format!("refresh materialized view concurrently {view}"));
        assert_eq!(said == tag, serves, "{index}: {said:?}");
    }
}

/// The error of a refresh, whose changes are undone with the variables it set.
fn wrong(s: &mut Session, concurrent: bool) -> String {
    let txn = s.txn();
    txn.sub_begin(s).unwrap();
    let error = again(s, concurrent).unwrap_err();
    txn.sub_abort(s).unwrap();
    s.guc.clear("search_path");
    error.message
}

#[test]
fn the_owner_runs_the_query_with_nothing_that_outlives_it_and_a_safe_path() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    let alice = s.need(CacheId::Authname, &["alice".into()]).unwrap().oid(1).unwrap();
    let user = s.user;
    again(s, false).unwrap();
    let limits = SecurityContext { restricted: true, ..SecurityContext::default() };
    assert_eq!(s.slot::<Ran>().0, [(alice, limits, Some("pg_catalog, pg_temp".to_owned()))]);
    assert_eq!((s.user, *s.slot::<SecurityContext>()), (user, SecurityContext::default()));
    assert_eq!(s.guc.get("search_path"), Some("\"$user\", public"));
}

#[test]
fn a_view_that_is_being_read_is_not_refreshed() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    let m = view(s);
    s.slot::<TablesInUse>().open(m);
    let text = "because it is being used by active queries in this session";
    assert_eq!(wrong(s, false), format!("cannot REFRESH MATERIALIZED VIEW \"m\" {text}"));
}

#[test]
fn nobody_can_write_a_view_after_a_refresh_that_fails() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    again(s, true).unwrap();
    assert_eq!(*s.slot::<ViewMaintenance>(), ViewMaintenance(0));
    shell.merge.fails.set(Some("DELETE"));
    assert_eq!(wrong(s, true), "the store failed");
    assert_eq!(*s.slot::<ViewMaintenance>(), ViewMaintenance(0));
    assert_eq!(*s.slot::<SecurityContext>(), SecurityContext::default());
    // The table of the changes is made outside the restricted operation.
    shell.merge.fails.set(Some("CREATE"));
    assert_eq!(wrong(s, true), "the store failed");
    assert_eq!(*s.slot::<SecurityContext>(), SecurityContext::default());
}

fn change_rule(s: &mut Session, change: impl Fn(&mut PgRewrite)) {
    let row = s.catalog().scan(s, PgRewrite::CATALOG, &[]).unwrap();
    let mut rule = PgRewrite::of(row.last().unwrap()).unwrap();
    change(&mut rule);
    s.catalog().update(s, PgRewrite::CATALOG, rule.row()).unwrap();
}

#[test]
fn a_view_whose_rule_is_damaged_is_not_refreshed() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    change_rule(s, |r| r.is_instead = false);
    let text = "the rule for materialized view \"m\" is not a SELECT INSTEAD OF rule";
    assert_eq!(wrong(s, false), text);
    change_rule(s, |r| {
        r.is_instead = true;
        let Node::List(mut actions) = from_text(&r.ev_action).unwrap() else { panic!("{r:?}") };
        actions.push(actions[0].clone());
        r.ev_action = to_text(&Node::List(actions));
    });
    let text = "the rule for materialized view \"m\" is not a single action";
    assert_eq!(wrong(s, false), text);
    let mut twice =
        PgRewrite::of(&s.catalog().scan(s, PgRewrite::CATALOG, &[]).unwrap()[0]).unwrap();
    twice.oid = s.catalog().new_oid(s, PgRewrite::CATALOG).unwrap();
    twice.rulename = "other".to_owned();
    s.catalog().insert(s, PgRewrite::CATALOG, twice.row()).unwrap();
    assert_eq!(wrong(s, false), "materialized view \"m\" has too many rules");
    let m = view(s);
    let class = PgClass::of(&s.need(CacheId::Reloid, &[m.into()]).unwrap()).unwrap();
    let class = PgClass { relhasrules: false, ..class };
    s.catalog().update(s, PgClass::CATALOG, class.row()).unwrap();
    let text = "materialized view \"m\" is missing rewrite information";
    assert_eq!(wrong(s, false), text);
}

#[test]
fn a_query_that_the_rules_make_two_of_is_refused() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    s.slot::<Pipeline>().rewrite = |_, query| Ok(vec![query.clone(), query]);
    assert_eq!(wrong(s, false), "unexpected rewrite result for REFRESH MATERIALIZED VIEW");
}

#[test]
fn a_table_is_made_from_a_prepared_statement() {
    let mut shell = with_view();
    shell.kit.session.txn().commit(&mut shell.kit.session).unwrap();
    // As `prepare prepared as select a, b from t` in the reference.
    assert_eq!(shell.run("create table t1 (x) as execute prepared"), ["=> TAG\tSELECT 2"]);
    assert_eq!(shell.run("\\rows t1"), ["=> ROW\t1\t10", "=> ROW\t2\t20"]);
    let empty = "create table t2 as execute prepared with no data";
    assert_eq!(shell.run(empty), ["=> TAG\tSELECT 0"]);
    assert_eq!(shell.run("\\rows t2"), Vec::<String>::new());
}

#[test]
fn the_pieces_of_other_crates_say_that_they_are_missing() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    s.slot::<Links>().new_heap = Links::default().new_heap;
    assert_eq!(wrong(s, false), "the session has no definition of tables");
    *s.slot::<Settings>() = Settings::default();
    assert_eq!(wrong(s, false), "the session has no configuration variables");
    let prepared = Links::default().prepared_select;
    let found = prepared(s, &Default::default(), &Vec::<(Oid, Option<Datum>)>::new().into(), "");
    assert_eq!(found.unwrap_err().message, "the session has no prepared statements");
}

#[test]
fn an_explained_query_makes_and_fills_its_relation() {
    let mut shell = with_view();
    let s = &mut shell.kit.session;
    let text = "create materialized view if not exists m2 as select a, b from t";
    let parsed = teseladb_rel_parse::parse(s, text).unwrap();
    let made = analyzed(s, parsed[0].stmt.as_ref().unwrap(), text).unwrap();
    let Some(Node::CreateTableAsStmt(stmt)) = made else { panic!("{made:?}") };
    let Explaining { table_exists, new_table, .. } = *s.slot::<Explaining>();
    assert!(!table_exists(s, &stmt).unwrap());
    let int = |name| Attribute::new(name, pg_type::INT4OID, -1, Oid::INVALID);
    let desc = Rc::new(TupleDesc::new(vec![int("a"), int("b")]));
    let mut dest = new_table(stmt.into.as_deref().unwrap()).unwrap();
    dest.start(s, &desc).unwrap();
    assert!(dest.row(s, &Row(vec![Some(1.into()), Some(10.into())])).unwrap());
    assert!(table_exists(s, &stmt).unwrap());
    let name = RangeVar { relname: Some("m2".to_owned()), ..RangeVar::default() };
    let view = open(s, &name, 1).unwrap().oid;
    let class = PgClass::of(&s.need(CacheId::Reloid, &[view.into()]).unwrap()).unwrap();
    assert_eq!((class.relkind, class.relispopulated), (pg_class::RELKIND_MATVIEW, true));
    shell.kit.session.txn().commit(&mut shell.kit.session).unwrap();
    assert_eq!(shell.run("\\rows m2"), ["=> ROW\t1\t10"]);
}
