use teseladb_rel_catalog::forms::{Form, PgAuthid, PgPolicy};
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Session};
use teseladb_rel_nodes::hooks::{Policies, RowSecurity};
use teseladb_rel_nodes::{
    ACL_SELECT, CmdType, Node, Query, RTEKind, RTEPermissionInfo, RangeTblEntry, RangeVar, SubLink,
    to_text,
};

use super::*;
use crate::double::shell::{Shell, compare};
use crate::tables::open;

#[test]
fn the_commands_of_policies_answer_as_the_reference() {
    compare(include_str!("policy.txt"));
}

/// A shell where each of these statements goes well, in a transaction.
fn after(statements: &[&str]) -> Shell {
    let mut shell = Shell::new();
    for text in statements {
        let said = shell.run(text);
        assert!(!said.iter().any(|l| l.contains("ERROR")), "{text}: {said:?}");
    }
    let s = &mut shell.kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
    shell
}

fn table(s: &mut Session, name: &str) -> Oid {
    let var = RangeVar { relname: Some(name.to_owned()), inh: true, ..RangeVar::default() };
    open(s, &var, 1).unwrap().oid
}

fn role(s: &mut Session, name: &str) -> Oid {
    s.need(CacheId::Authname, &[name.into()]).unwrap().oid(1).unwrap()
}

fn reads(table: Oid, as_user: Oid) -> Query {
    let relkind = b'r';
    let entry = RangeTblEntry { relid: table, relkind, perminfoindex: 1, ..Default::default() };
    let info = RTEPermissionInfo {
        relid: table,
        required_perms: ACL_SELECT,
        check_as_user: as_user,
        ..Default::default()
    };
    Query {
        command_type: CmdType::CmdSelect,
        rtable: vec![entry.into()],
        rteperminfos: vec![info.into()],
        ..Query::default()
    }
}

fn ask(s: &mut Session, query: &Query) -> SqlResult<RowSecurity> {
    let secure = s.slot::<Policies>().0;
    secure(s, query, 1)
}

const TABLE: [&str; 6] = [
    "create role alice",
    "create role bob",
    "set role alice",
    "create table t (a int)",
    "create policy p on t to bob using (a > 1)",
    "alter table t enable row level security",
];

#[test]
fn a_view_asks_for_the_policies_of_its_owner() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    let (t, alice, bob) = (table(s, "t"), role(s, "alice"), role(s, "bob"));
    s.user = role(s, "bob");
    assert_eq!(ask(s, &reads(t, Oid::INVALID)).unwrap().quals.len(), 1);
    let owner = ask(s, &reads(t, alice)).unwrap();
    assert_eq!(owner, RowSecurity { depends: true, ..RowSecurity::default() });
    s.user = alice;
    assert_eq!(ask(s, &reads(t, bob)).unwrap().quals.len(), 1);
}

#[test]
fn a_subquery_of_a_policy_asks_for_the_permissions_of_the_same_user() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    let (t, bob) = (table(s, "t"), role(s, "bob"));
    let entry = RangeTblEntry { rtekind: RTEKind::RteRelation, relid: t, ..Default::default() };
    let info = RTEPermissionInfo { relid: t, ..RTEPermissionInfo::default() };
    let inner =
        Query { rtable: vec![entry.into()], rteperminfos: vec![info.into()], ..Query::default() };
    let qual: Node = SubLink { subselect: Some(inner.into()), ..SubLink::default() }.into();
    let filter = [(pg_policy::POLRELID, Datum::Oid(t))];
    let row = s.catalog().scan(s, PgPolicy::CATALOG, &filter).unwrap().remove(0);
    let row = PgPolicy { polqual: Some(to_text(&qual)), ..PgPolicy::of(&row).unwrap() };
    s.catalog().update(s, PgPolicy::CATALOG, row.row()).unwrap();
    let found = ask(s, &reads(t, bob)).unwrap();
    assert!(found.sublinks);
    let Node::SubLink(link) = &found.quals[0] else { panic!("{found:?}") };
    let Some(Node::Query(inner)) = &link.subselect else { panic!("{found:?}") };
    let Node::RTEPermissionInfo(info) = &inner.rteperminfos[0] else { panic!("{found:?}") };
    assert_eq!(info.check_as_user, bob);
}

#[test]
fn the_checks_of_the_foreign_keys_see_all_the_rows_of_the_owner() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    let (t, alice) = (table(s, "t"), role(s, "alice"));
    let relation = s.relation(t).unwrap();
    force(s, &relation, true).unwrap();
    teseladb_rel_catalog::increment(s).unwrap();
    assert_eq!(status(s, t, alice, false).unwrap(), Status::Enabled);
    let free = SecurityContext { no_force_rls: true, ..SecurityContext::default() };
    let found = as_user(s, alice, free, |s| status(s, t, Oid::INVALID, false)).unwrap();
    assert_eq!(found, Status::NotForUser);
    let bob = role(s, "bob");
    let found = as_user(s, bob, free, |s| status(s, t, Oid::INVALID, false)).unwrap();
    assert_eq!(found, Status::Enabled);
}

#[test]
fn a_catalog_and_what_is_not_a_table_have_no_policies() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    s.user = role(s, "bob");
    assert_eq!(status(s, PgAuthid::CATALOG, Oid::INVALID, false).unwrap(), Status::None);
    assert_eq!(status(s, Oid(99_999_999), Oid::INVALID, false).unwrap(), Status::None);
    let mut query = reads(PgAuthid::CATALOG, Oid::INVALID);
    assert_eq!(ask(s, &query).unwrap(), RowSecurity::default());
    let Node::RangeTblEntry(entry) = &mut query.rtable[0] else { unreachable!() };
    entry.relkind = b'v';
    entry.perminfoindex = 0;
    assert_eq!(ask(s, &query).unwrap(), RowSecurity::default());
}

#[test]
fn an_entry_without_its_permissions_is_an_error() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    let t = table(s, "t");
    let mut query = reads(t, Oid::INVALID);
    query.rteperminfos.clear();
    let message = format!("invalid perminfoindex 1 in RTE with relid {t}");
    assert_eq!(ask(s, &query).unwrap_err().message, message);
    let other = RTEPermissionInfo { relid: Oid(5), ..RTEPermissionInfo::default() };
    query.rteperminfos.push(other.into());
    let message = format!(
        "permission info at index 1 (with relid=5) does not match provided RTE (with relid={t})"
    );
    assert_eq!(ask(s, &query).unwrap_err().message, message);
}

#[test]
fn a_policy_that_is_not_there() {
    let mut shell = after(&TABLE);
    let s = &mut shell.kit.session;
    let t = table(s, "t");
    assert!(policy_oid(s, t, "p", false).unwrap().is_valid());
    assert_eq!(policy_oid(s, t, "q", true).unwrap(), Oid::INVALID);
    let message = "policy \"q\" for table \"t\" does not exist";
    assert_eq!(policy_oid(s, t, "q", false).unwrap_err().message, message);
    let gone = Oid(99_999_999);
    assert_eq!(remove(s, gone).unwrap_err().message, "could not find tuple for policy 99999999");
}
