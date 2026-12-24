//! `LOCK TABLE`. What is locked and the errors are those the reference gives for the same relations.

use std::collections::BTreeMap;

use teseladb_rel_catalog::acl::{Acl, AclItem, PUBLIC};
use teseladb_rel_catalog::forms::{Form, PgDatabase, PgInherits};
use teseladb_rel_core::ids::{pg_class, pg_namespace, pg_type as t};
use teseladb_rel_core::{
    CacheId, Datum, Oid, Relation, Session, SqlError, SqlResult, SqlState, states,
};
use teseladb_rel_nodes::{
    ACL_USAGE, CmdType, LockStmt, Node, Query, RTEKind, RTEPermissionInfo, RangeTblEntry, RangeVar,
};
use teseladb_rel_testkit::{Kit, TableLocks};

use super::{ViewQuery, lock_tables};

const ACCESS_SHARE: i32 = 1;
const SHARE: i32 = 5;
const ACCESS_EXCLUSIVE: i32 = 8;
/// The owner of the relations and a role that can do nothing with them.
const OWNER: Oid = Oid(10);
const OTHER: Oid = Oid(70_001);
/// The schema `public`.
const PUBLIC_SCHEMA: Oid = Oid(2200);

/// The queries of the views.
#[derive(Default)]
struct Views(BTreeMap<Oid, Query>);

fn query_of(s: &mut Session, view: &Relation) -> SqlResult<Query> {
    let query = s.slot::<Views>().0.get(&view.oid).cloned();
    query.ok_or_else(|| SqlError::internal("failed to find _RETURN rule for view"))
}

fn kit() -> Kit {
    let mut kit = Kit::new(&[]);
    *kit.session.slot::<ViewQuery>() = ViewQuery(query_of);
    let (catalog, oid) = (kit.session.catalog(), kit.session.database);
    let database = PgDatabase { oid, datname: "d".into(), datdba: OWNER, ..PgDatabase::default() };
    catalog.insert(&mut kit.session, PgDatabase::CATALOG, database.row()).unwrap();
    // Everyone can use the schema of the tables.
    let item = AclItem { grantee: PUBLIC, grantor: OWNER, bits: ACL_USAGE };
    let schema = kit.session.need(CacheId::Namespaceoid, &[PUBLIC_SCHEMA.into()]).unwrap();
    let schema = schema.with(pg_namespace::NSPACL, Some(Acl(vec![item]).to_datum().unwrap()));
    catalog.update(&mut kit.session, pg_namespace::NAMESPACE_RELATION_ID, schema).unwrap();
    kit
}

fn table(kit: &mut Kit, name: &str) -> Oid {
    kit.table(name, &[("a", t::INT8OID)], &[])
}

fn change(kit: &mut Kit, relation: Oid, column: i16, value: Datum) {
    let s = &mut kit.session;
    let catalog = s.catalog();
    let row = s.need(CacheId::Reloid, &[relation.into()]).unwrap().with(column, Some(value));
    catalog.update(s, pg_class::RELATION_RELATION_ID, row).unwrap();
}

/// A query that reads relations, each with the role that reads it and whether those that inherit from it are read too.
fn reads(kit: &mut Kit, relations: &[(Oid, Oid, bool)]) -> Query {
    let mut query = Query { command_type: CmdType::CmdSelect, ..Query::default() };
    for (relation, user, inh) in relations {
        query.rteperminfos.push(Node::from(RTEPermissionInfo {
            relid: *relation,
            check_as_user: *user,
            ..RTEPermissionInfo::default()
        }));
        query.rtable.push(Node::from(RangeTblEntry {
            rtekind: RTEKind::RteRelation,
            relid: *relation,
            relkind: kit.session.relation(*relation).unwrap().kind,
            inh: *inh,
            perminfoindex: query.rteperminfos.len() as u32,
            ..RangeTblEntry::default()
        }));
    }
    query
}

fn view(kit: &mut Kit, name: &str, relations: &[(Oid, Oid, bool)]) -> Oid {
    let view = table(kit, name);
    change(kit, view, pg_class::RELKIND, pg_class::RELKIND_VIEW.into());
    let query = reads(kit, relations);
    kit.session.slot::<Views>().0.insert(view, query);
    view
}

fn inherits(kit: &mut Kit, child: Oid, parent: Oid) {
    let row =
        PgInherits { inhrelid: child, inhparent: parent, inhseqno: 1, inhdetachpending: false };
    let catalog = kit.session.catalog();
    catalog.insert(&mut kit.session, PgInherits::CATALOG, row.row()).unwrap();
    change(kit, parent, pg_class::RELHASSUBCLASS, true.into());
}

fn lock(kit: &mut Kit, name: &str, inh: bool, mode: i32, nowait: bool) -> SqlResult<Vec<Oid>> {
    let var = RangeVar { relname: Some(name.into()), inh, ..RangeVar::default() };
    let stmt = LockStmt { relations: vec![Node::from(var)], mode, nowait };
    kit.session.slot::<TableLocks>().held.clear();
    lock_tables(&mut kit.session, &stmt)?;
    let mut held = Vec::new();
    for (table, how) in std::mem::take(&mut kit.session.slot::<TableLocks>().held) {
        assert_eq!(how, mode);
        // The name is looked for again after its lock, which takes it twice.
        if !held.contains(&table) {
            held.push(table);
        }
    }
    Ok(held)
}

fn error(kit: &mut Kit, name: &str, mode: i32) -> (SqlState, String) {
    let error = lock(kit, name, true, mode, true).unwrap_err();
    (error.code, error.message.to_string())
}

#[test]
fn a_table_is_locked_with_those_that_inherit_from_it() {
    let mut kit = kit();
    let (parent, child, grandchild) =
        (table(&mut kit, "p"), table(&mut kit, "c"), table(&mut kit, "g"));
    inherits(&mut kit, child, parent);
    inherits(&mut kit, grandchild, child);
    let all = lock(&mut kit, "p", true, ACCESS_EXCLUSIVE, false).unwrap();
    assert_eq!(all, [parent, child, grandchild]);
    // `ONLY`.
    assert_eq!(lock(&mut kit, "p", false, SHARE, false).unwrap(), [parent]);
}

#[test]
fn a_view_is_locked_with_what_it_reads() {
    let mut kit = kit();
    let (one, two, child) = (table(&mut kit, "one"), table(&mut kit, "two"), table(&mut kit, "c"));
    inherits(&mut kit, child, one);
    let inner = view(&mut kit, "inner", &[(one, OWNER, true), (two, OWNER, true)]);
    let outer = view(&mut kit, "outer", &[(inner, OWNER, true)]);
    let all = lock(&mut kit, "outer", true, SHARE, false).unwrap();
    assert_eq!(all, [outer, inner, one, child, two]);
    // A table read with `ONLY`.
    let only = view(&mut kit, "just", &[(one, OWNER, false)]);
    assert_eq!(lock(&mut kit, "just", true, SHARE, false).unwrap(), [only, one]);
}

#[test]
fn a_view_that_reads_itself_is_locked_once() {
    let mut kit = kit();
    let first = view(&mut kit, "first", &[]);
    let second = view(&mut kit, "second", &[(first, OWNER, true)]);
    let query = reads(&mut kit, &[(second, OWNER, true)]);
    kit.session.slot::<Views>().0.insert(first, query);
    assert_eq!(lock(&mut kit, "first", true, SHARE, false).unwrap(), [first, second]);
}

#[test]
fn only_tables_and_views_are_locked() {
    let mut kit = kit();
    let base = table(&mut kit, "t");
    kit.index(base, "i", &[1], false);
    let refused = lock(&mut kit, "i", true, SHARE, false).unwrap_err();
    assert_eq!(refused.code, states::WRONG_OBJECT_TYPE);
    assert_eq!(refused.message, "cannot lock relation \"i\"");
    assert_eq!(
        refused.fields.detail.as_deref(),
        Some("This operation is not supported for indexes.")
    );
    let missing = (states::UNDEFINED_TABLE, "relation \"nope\" does not exist".to_owned());
    assert_eq!(error(&mut kit, "nope", SHARE), missing);
}

#[test]
fn a_lock_that_others_have_is_not_waited_for_with_nowait() {
    let mut kit = kit();
    let (parent, child) = (table(&mut kit, "p"), table(&mut kit, "c"));
    inherits(&mut kit, child, parent);
    view(&mut kit, "v", &[(parent, OWNER, true)]);
    let busy = |name: &str| {
        let message = format!("could not obtain lock on relation \"{name}\"");
        (states::LOCK_NOT_AVAILABLE, message)
    };
    for (taken, asked) in [("p", "p"), ("c", "p"), ("p", "v"), ("c", "v")] {
        let relation = if taken == "p" { parent } else { child };
        kit.session.slot::<TableLocks>().taken = vec![relation];
        assert_eq!(error(&mut kit, asked, SHARE), busy(taken), "{taken} {asked}");
    }
}

#[test]
fn who_cannot_write_a_table_cannot_lock_it() {
    let mut kit = kit();
    let base = table(&mut kit, "t");
    view(&mut kit, "v", &[(base, OWNER, true)]);
    kit.session.user = OTHER;
    let denied =
        |what: &str| (states::INSUFFICIENT_PRIVILEGE, format!("permission denied for {what}"));
    for mode in [ACCESS_SHARE, SHARE] {
        assert_eq!(error(&mut kit, "t", mode), denied("table t"));
        assert_eq!(error(&mut kit, "v", mode), denied("view v"));
    }
    // One view that reads with the privileges of who uses it, by its owner and by a role that may not read the table.
    kit.session.user = OWNER;
    let invoker = view(&mut kit, "own", &[(base, Oid::INVALID, true)]);
    assert_eq!(lock(&mut kit, "own", true, SHARE, false).unwrap(), [invoker, base]);
    let strange = view(&mut kit, "strange", &[(base, OTHER, true)]);
    assert!(strange.is_valid());
    assert_eq!(error(&mut kit, "strange", SHARE), denied("table t"));
}
