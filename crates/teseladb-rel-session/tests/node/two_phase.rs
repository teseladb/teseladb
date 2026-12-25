//! The prepared transactions that changed the schema: they hold back no other change, and the version of the schema moves
//! when they commit (031 contracts/schema-lease.md, 033 FR-011).

use std::rc::Rc;

use teseladb_rel_catalog::lease::Host;
use teseladb_rel_core::Oid;
use teseladb_rel_txn::client;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::service::Txns;

use crate::statements::Client;

/// Two sessions of a node that takes prepared transactions. Neither waits for ever.
fn both() -> (Client, Client) {
    let one = Client::new();
    let two = one.another();
    let ready = |mut c: Client| {
        c.session.guc.set("max_prepared_transactions", "10");
        c.send("set statement_timeout = '10s'");
        c
    };
    (ready(one), ready(two))
}

/// The committed version of the schema of the database.
fn version(c: &mut Client) -> u64 {
    let host = c.core.leases().host.clone();
    let database = c.session.database;
    host.committed(&mut c.session, database).expect("a version")
}

fn prepare(c: &mut Client, change: &str, name: &str) {
    c.send("begin");
    let made = c.send(change);
    assert!(!made.contains("ERROR"), "{made}");
    assert_eq!(c.send(&format!("prepare transaction '{name}'")), "[PREPARE TRANSACTION]\n");
}

/// The tables of the test that a session finds.
fn tables(c: &mut Client) -> String {
    let there = "select relname from pg_class where relname in ('a', 'b') order by 1";
    c.send(there).lines().filter(|l| l.len() == 1).collect()
}

#[test]
fn a_prepared_change_of_the_schema_holds_back_no_other() {
    let (mut one, mut two) = both();
    let before = version(&mut one);
    prepare(&mut one, "create table a (i int)", "x");
    assert_eq!(version(&mut one), before);
    // Of its own session and of another.
    assert_eq!(two.send("create table b (i int)"), "[CREATE TABLE]\n");
    assert_eq!(one.send("alter table b add j int"), "[ALTER TABLE]\n");
    assert_eq!(version(&mut two), before + 2);
    assert_eq!((tables(&mut one), tables(&mut two)), ("b".into(), "b".into()));
    // It goes on from the version that the others left.
    assert_eq!(two.send("commit prepared 'x'"), "[COMMIT PREPARED]\n");
    assert_eq!(version(&mut two), before + 3);
    assert_eq!((tables(&mut one), tables(&mut two)), ("ab".into(), "ab".into()));
    assert_eq!(one.send("insert into a values (1)"), "[INSERT 0 1]\n");
}

#[test]
fn two_prepared_changes_commit_in_either_order() {
    for order in [["x", "y"], ["y", "x"]] {
        let (mut one, mut two) = both();
        let before = version(&mut one);
        prepare(&mut one, "create table a (i int)", "x");
        prepare(&mut two, "create table b (i int)", "y");
        for (n, name) in (1..).zip(order) {
            let done = two.send(&format!("commit prepared '{name}'"));
            assert_eq!(done, "[COMMIT PREPARED]\n");
            assert_eq!(version(&mut one), before + n);
            let there = if n == 2 { "ab" } else { ["a", "b"][usize::from(name == "y")] };
            assert_eq!((tables(&mut one), tables(&mut two)), (there.into(), there.into()));
        }
    }
}

#[test]
fn a_prepared_change_that_is_undone_leaves_the_version_there_was() {
    let (mut one, mut two) = both();
    let before = version(&mut one);
    prepare(&mut one, "create table a (i int)", "x");
    assert_eq!(two.send("rollback prepared 'x'"), "[ROLLBACK PREPARED]\n");
    assert_eq!(version(&mut two), before);
    assert_eq!((tables(&mut one), tables(&mut two)), (String::new(), String::new()));
    assert_eq!(two.send("create table a (i int)"), "[CREATE TABLE]\n");
}

#[test]
fn a_prepared_change_of_a_role_moves_the_version_of_the_shared_catalogs() {
    let (mut one, mut two) = both();
    let shared = |c: &mut Client| {
        let host = c.core.leases().host.clone();
        host.committed(&mut c.session, Oid::INVALID).expect("a version")
    };
    let (own, before) = (version(&mut one), shared(&mut one));
    prepare(&mut one, "create role r", "x");
    assert_eq!(two.send("create role q"), "[CREATE ROLE]\n");
    assert_eq!(two.send("commit prepared 'x'"), "[COMMIT PREPARED]\n");
    assert_eq!((version(&mut two), shared(&mut two)), (own, before + 2));
    let roles = "select rolname from pg_authid where rolname in ('q', 'r') order by 1";
    assert_eq!(one.send(roles), "rolname\nq\nr\n[SELECT 2]\n");
}

/// The node of who commits it falls once it wrote the version: nobody sees it without the catalogs, the next change gets
/// the version when the one that fell has said nothing for long, and the prepared one can still commit.
#[test]
fn who_commits_a_prepared_change_can_fall_half_way() {
    let (mut one, mut two) = both();
    let before = version(&mut one);
    prepare(&mut one, "create table a (i int)", "x");
    two.send("begin");
    let cluster: Rc<dyn Cluster> = two.cluster.clone();
    let record = client::Client::new(cluster.clone()).prepared_as("x").unwrap().unwrap();
    let mut attempt = client::Client::resume(&cluster, &record).unwrap().unwrap();
    let own = Txns::new(cluster).client(&mut two.session).unwrap();
    own.borrow_mut().exchange(&mut attempt);
    let (host, database) = (two.core.leases().host.clone(), two.session.database);
    assert!(host.advance(&mut two.session, database, before).unwrap());
    own.borrow_mut().exchange(&mut attempt);
    drop(attempt);
    two.send("rollback");
    let busy = "ERROR: prepared transaction with identifier \"x\" is busy\n";
    for end in ["commit", "rollback"] {
        assert_eq!(one.send(&format!("{end} prepared 'x'")), busy);
    }
    assert_eq!((version(&mut one), tables(&mut one)), (before, String::new()));
    assert_eq!(one.send("create table b (i int)"), "[CREATE TABLE]\n");
    assert_eq!((version(&mut two), tables(&mut two)), (before + 1, "b".into()));
    assert_eq!(two.send("commit prepared 'x'"), "[COMMIT PREPARED]\n");
    assert_eq!((version(&mut one), tables(&mut one)), (before + 2, "ab".into()));
}
