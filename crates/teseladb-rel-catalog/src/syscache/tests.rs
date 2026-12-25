use super::*;
use crate::acl::{Recurse, is_superuser, roles_is_member_of};
use crate::bootstrap;
use crate::bootstrap::initial;
use crate::forms::{Form, PgAuthid, PgDatabase, PgNamespace, PgType};
use crate::lease::{Leases, MemoryHost};
use crate::testing::{kit, role};
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::services::Isolation;

const PUBLIC: Oid = Oid(2200);

fn schema(oid: u32, name: &str) -> Row {
    let owner = bootstrap::BOOTSTRAP_SUPERUSER;
    PgNamespace { oid: Oid(oid), nspname: name.into(), nspowner: owner, nspacl: None }.row()
}

fn exists(s: &mut Session, name: &str) -> bool {
    s.lookup(CacheId::Namespacename, &[name.into()]).unwrap().is_some()
}

#[test]
fn the_catalogs_are_found_by_their_caches() {
    let mut kit = kit();
    let s = &mut kit.session;
    let row = s.need(CacheId::Relnamensp, &["pg_type".into(), Oid(11).into()]).unwrap();
    assert_eq!(row.oid(1).unwrap(), PgType::CATALOG);
    let rel = s.relation(PgType::CATALOG).unwrap();
    assert_eq!((rel.primary_key.as_slice(), rel.kind), (&[1i16][..], b'r'));
    let index = s.relation(rel.indexes[0]).unwrap();
    assert_eq!((index.table, index.index.as_ref().unwrap().unique), (rel.oid, true));
    assert_eq!(s.type_info(pg_type::INT4OID).unwrap().array, pg_type::INT4ARRAYOID);
    let named = s.catalog().list(s, CacheId::Procnameargsnsp, &["abs".into()]).unwrap();
    assert!(named.len() >= 6 && named.iter().all(|r| r.str(pg_proc::PRONAME).unwrap() == "abs"));
}

#[test]
fn a_change_is_seen_by_the_session_and_goes_with_its_transaction() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (catalog, txn) = (s.catalog(), s.txn());
    assert!(!exists(s, "a"));
    let first = catalog.version(s);
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    catalog.insert(s, PgNamespace::CATALOG, schema(20000, "a")).unwrap();
    increment(s).unwrap();
    assert!(exists(s, "a") && catalog.version(s) > first);
    txn.sub_begin(s).unwrap();
    catalog.insert(s, PgNamespace::CATALOG, schema(20001, "b")).unwrap();
    assert!(exists(s, "b"));
    let inside = catalog.version(s);
    txn.sub_abort(s).unwrap();
    assert!(exists(s, "a") && !exists(s, "b") && catalog.version(s) > inside);
    let last = catalog.version(s);
    txn.rollback(s).unwrap();
    assert!(!exists(s, "a") && catalog.version(s) > last);
}

#[test]
fn a_row_is_changed_and_removed_by_its_key() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (catalog, txn) = (s.catalog(), s.txn());
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    catalog.insert(s, PgNamespace::CATALOG, schema(20000, "a")).unwrap();
    catalog.update(s, PgNamespace::CATALOG, schema(20000, "c")).unwrap();
    assert!(!exists(s, "a") && exists(s, "c"));
    catalog.delete(s, PgNamespace::CATALOG, &schema(20000, "c")).unwrap();
    assert!(!exists(s, "c"));
    assert!(catalog.update(s, PgNamespace::CATALOG, schema(20000, "c")).is_err());
}

#[test]
fn a_name_already_used_is_a_duplicate_with_its_key() {
    let mut kit = kit();
    let s = &mut kit.session;
    let error = s.catalog().insert(s, PgNamespace::CATALOG, schema(20000, "public")).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(
        error.message,
        "duplicate key value violates unique constraint \"pg_namespace_nspname_index\""
    );
    assert_eq!(error.fields.detail.as_deref(), Some("Key (nspname)=(public) already exists."));
    assert!(s.lookup(CacheId::Namespaceoid, &[PUBLIC.into()]).unwrap().is_some());
}

/// Commits a change of a row of a catalog, read without the cache.
fn commit<F: Form>(s: &mut Session, oid: Oid, change: impl FnOnce(&mut F)) {
    let (catalog, txn) = (s.catalog(), s.txn());
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let row = catalog.scan(s, F::CATALOG, &[(1, oid.into())]).unwrap().swap_remove(0);
    let mut form = F::of(&row).unwrap();
    change(&mut form);
    catalog.update(s, F::CATALOG, form.row()).unwrap();
    txn.commit(s).unwrap();
}

#[test]
fn a_change_of_a_shared_catalog_alone_is_seen_after_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    let database = s.database;
    let limit = |s: &mut Session| {
        let row = s.need(CacheId::Databaseoid, &[database.into()]).unwrap();
        PgDatabase::of(&row).unwrap().datconnlimit
    };
    assert_eq!(limit(s), -1);
    commit::<PgDatabase>(s, database, |form| form.datconnlimit = 77);
    assert_eq!(limit(s), 77);
}

#[test]
fn a_role_that_is_no_longer_a_superuser_is_not_taken_for_one() {
    let mut kit = kit();
    let s = &mut kit.session;
    let oid = Oid(20_000);
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    role(s, oid, "boss", true);
    txn.commit(s).unwrap();
    assert!(is_superuser(s, oid).unwrap());
    commit::<PgAuthid>(s, oid, |form| form.rolsuper = false);
    assert!(!is_superuser(s, oid).unwrap());
}

#[test]
fn what_is_worked_out_of_the_catalogs_ends_with_a_change_of_another_core() {
    let initial = initial().unwrap();
    let host = MemoryHost::new();
    let other = Leases::new(Rc::new(host.core(2)));
    let catalog = RelCatalog::new(&initial, Rc::new(Leases::new(Rc::new(host)))).unwrap();
    let mut kit = teseladb_rel_testkit::Kit::with_catalogs(&[], initial.tables, |services| {
        teseladb_rel_core::Services { catalog: Rc::new(catalog), ..services }
    });
    let s = &mut kit.session;
    let user = s.user;
    let mut before = roles_is_member_of(s, user, Recurse::Members).unwrap();
    for database in [s.database, Oid::INVALID] {
        let version = s.catalog().version(s);
        assert_eq!(s.catalog().version(s), version);
        other.change(s, database).unwrap();
        // Nobody reads the catalogs between the change and the question.
        let after = roles_is_member_of(s, user, Recurse::Members).unwrap();
        assert!(!Rc::ptr_eq(&before, &after), "{database}");
        assert!(s.catalog().version(s) > version, "{database}");
        before = after;
    }
}

#[test]
fn what_a_statement_writes_by_itself_is_seen_and_changes_the_version() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (catalog, txn, store) = (s.catalog(), s.txn(), s.store());
    let first = catalog.version(s);
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    assert!(!exists(s, "a"));
    catalog.touched(s, PgNamespace::CATALOG).unwrap();
    let relation = s.relation(PgNamespace::CATALOG).unwrap();
    store.insert(s, &relation, &schema(20000, "a"), None).unwrap();
    txn.command_counter_increment(s).unwrap();
    assert!(exists(s, "a"));
    txn.commit(s).unwrap();
    assert!(exists(s, "a") && catalog.version(s) != first);
}

/// A row of statistics of the first column of a table, which says that a part of its values is null.
fn measured(table: Oid, nulls: f32) -> Row {
    let mut row = vec![None; pg_statistic::NATTS_PG_STATISTIC as usize];
    let mut set = |column: i16, value: Datum| row[column as usize - 1] = Some(value);
    set(pg_statistic::STARELID, table.into());
    set(pg_statistic::STAATTNUM, 1i16.into());
    set(pg_statistic::STAINHERIT, false.into());
    set(pg_statistic::STANULLFRAC, nulls.into());
    for column in [pg_statistic::STAWIDTH, pg_statistic::STADISTINCT] {
        let zero = if column == pg_statistic::STAWIDTH { 0i32.into() } else { 0f32.into() };
        set(column, zero);
    }
    for slot in 0..5 {
        set(pg_statistic::STAKIND1 + slot, 0i16.into());
        set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
        set(pg_statistic::STACOLL1 + slot, Oid::INVALID.into());
    }
    Row(row)
}

fn nulls(s: &mut Session) -> Option<f32> {
    let key = [PgType::CATALOG.into(), 1i16.into(), false.into()];
    let row = s.lookup(CacheId::Statrelattinh, &key).unwrap()?;
    Some(row.need(pg_statistic::STANULLFRAC).unwrap().as_f32().unwrap())
}

#[test]
fn what_was_read_stays_when_only_statistics_are_written() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (catalog, txn) = (s.catalog(), s.txn());
    let statistics = pg_statistic::STATISTIC_RELATION_ID;
    let read = |s: &mut Session| {
        (s.relation(PgType::CATALOG).unwrap(), s.type_info(pg_type::INT4OID).unwrap())
    };
    let same = |a: &(Rc<Relation>, Rc<TypeInfo>), b: &(Rc<Relation>, Rc<TypeInfo>)| {
        Rc::ptr_eq(&a.0, &b.0) && Rc::ptr_eq(&a.1, &b.1)
    };
    let before = read(s);
    let version = catalog.version(s);
    assert_eq!(nulls(s), None);
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    catalog.insert(s, statistics, measured(PgType::CATALOG, 0.25)).unwrap();
    assert!(same(&before, &read(s)), "what the core had");
    assert!(catalog.version(s) > version, "the plans made with others are not good");
    nulls(s);
    txn.command_counter_increment(s).unwrap();
    assert_eq!(nulls(s), Some(0.25));
    catalog.update(s, statistics, measured(PgType::CATALOG, 0.5)).unwrap();
    nulls(s);
    txn.command_counter_increment(s).unwrap();
    assert_eq!(nulls(s), Some(0.5));
    assert!(same(&before, &read(s)));
    // Any other change leaves nothing of what was read.
    catalog.insert(s, PgNamespace::CATALOG, schema(20000, "a")).unwrap();
    assert!(!same(&before, &read(s)));
    txn.rollback(s).unwrap();
    assert_eq!(nulls(s), None);
}

#[test]
fn a_change_of_another_core_is_seen_after_statistics_are_written() {
    let initial = initial().unwrap();
    let host = MemoryHost::new();
    let other = Leases::new(Rc::new(host.core(2)));
    let catalog = RelCatalog::new(&initial, Rc::new(Leases::new(Rc::new(host)))).unwrap();
    let mut kit = teseladb_rel_testkit::Kit::with_catalogs(&[], initial.tables, |services| {
        teseladb_rel_core::Services { catalog: Rc::new(catalog), ..services }
    });
    let s = &mut kit.session;
    let (catalog, txn) = (s.catalog(), s.txn());
    let before = s.relation(PgType::CATALOG).unwrap();
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let statistics = pg_statistic::STATISTIC_RELATION_ID;
    catalog.insert(s, statistics, measured(PgType::CATALOG, 0.25)).unwrap();
    assert!(Rc::ptr_eq(&before, &s.relation(PgType::CATALOG).unwrap()));
    let database = s.database;
    other.change(s, database).unwrap();
    assert!(!Rc::ptr_eq(&before, &s.relation(PgType::CATALOG).unwrap()));
    txn.rollback(s).unwrap();
}
