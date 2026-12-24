//! What a new cluster runs through the stages of a session.

use teseladb_rel_catalog::system_views::{FUNCTIONS, install, run};
use teseladb_rel_core::services::Isolation;

use super::{kit, rows};

/// The body the first rows give to a function whose own is SQL.
const NOT_YET: &str = "select proname from pg_proc where prosrc like 'see system%'";

#[test]
fn every_function_of_the_system_has_its_body() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
    assert_eq!(rows(s, NOT_YET).unwrap().lines().count(), 45);
    s.guc.set("search_path", "pg_catalog");
    run(s, FUNCTIONS).unwrap();
    assert_eq!(rows(s, NOT_YET).unwrap(), "");
    let given = rows(
        s,
        "select oid, proname, pronargs, pronargdefaults, provolatile, proisstrict, proparallel, \
         procost, prosqlbody is not null, prosrc from pg_proc where prolang = 14 and oid < 10000 \
         order by oid",
    );
    assert_eq!(given.unwrap(), include_str!("data/system_functions.out"));
    assert_eq!(rows(s, "select bit_length('abc')").unwrap(), "24\n");
}

#[test]
fn a_new_cluster_has_the_views_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
    install(s, |_| Ok(()), |_| Ok(())).unwrap();
    let given = rows(
        s,
        "select relnamespace::regnamespace, relname, relkind, relnatts, \
         coalesce(array_length(relacl, 1), 0) from pg_class where oid >= 12000 and oid < 16384 \
         and relkind in ('v', 'r') order by relnamespace, relname",
    );
    assert_eq!(given.unwrap(), include_str!("data/system_views.out"));
}
