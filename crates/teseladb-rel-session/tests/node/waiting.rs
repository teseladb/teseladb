//! A session that waits for the lock of another does not stop that one from changing the schema.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_txn::port::Cluster;

use crate::statements::{Client, when_it_waits};

/// Changes of the schema, more than the two versions that can be in use at a time.
const CHANGES: [&str; 6] = [
    "create temp table one (i int)",
    "create temp table two (i int primary key, t text)",
    "drop table one",
    "alter table other add column b int",
    "create table more (a int)",
    "alter table other drop column a",
];

/// How long one of them may take, in milliseconds: with a deadlock, or until a lease ends, it would take longer.
const SOON_MS: u64 = 900;

/// Runs a statement that has to wait for what another session did, which then changes the schema and lets it go.
fn check(does: &[&str], waits: &str, frees: &'static str, answer: &str) {
    let mut c = Client::new();
    for text in ["create table t (a int, b text)", "insert into t values (1, 'a')"] {
        assert!(!c.send(text).contains("ERROR"));
    }
    c.send("create table other (a int)");
    let mut holder = c.another();
    for text in does {
        assert!(!holder.send(text).contains("ERROR"), "{text}");
    }
    let changed = Rc::new(Cell::new(false));
    let told = changed.clone();
    let cluster = c.cluster.clone();
    when_it_waits(&c.cluster, move || {
        for text in CHANGES {
            let before = cluster.now().physical;
            let made = holder.send(text);
            assert!(!made.contains("ERROR"), "{text}: {made}");
            let took = cluster.now().physical - before;
            assert!(took < SOON_MS, "{text}: {took}");
        }
        assert!(!holder.send(frees).contains("ERROR"));
        told.set(true);
    });
    assert_eq!(c.send(waits), answer, "{waits}");
    assert!(changed.get(), "{waits}");
    assert_eq!(c.send("select b from other"), "b\n[SELECT 0]\n");
}

#[test]
fn whoever_waits_for_an_advisory_lock_holds_no_change_back() {
    let lock = "select pg_advisory_lock(7)";
    check(&[lock], lock, "select pg_advisory_unlock(7)", "pg_advisory_lock\n\n[SELECT 1]\n");
}

#[test]
fn whoever_waits_for_a_row_holds_no_change_back() {
    let does = ["begin", "update t set b = 'b'"];
    check(&does, "update t set b = b || 'c' returning b", "commit", "b\nbc\n[UPDATE 1]\n");
}

#[test]
fn whoever_waits_for_a_table_holds_no_change_back() {
    let does = ["begin", "lock table t"];
    check(&does, "select b from t", "commit", "b\na\n[SELECT 1]\n");
}

/// A function that waits as `waits` says and then uses another table with a plan it made in the call before. While it waits
/// the table changes, and what the function does then is by the table as it is.
fn check_after(does: &[&str], waits: &str, frees: &'static str) {
    let mut c = Client::new();
    let body = format!(
        "create function f(k int) returns text language plpgsql as $$ declare o other; begin {waits}; \
         insert into other values (k) returning * into o; return o::text; end $$"
    );
    for text in [
        "create table t (a int primary key, b text)",
        "insert into t values (1, 'a')",
        "create table other (a int, c text)",
        &body,
    ] {
        assert!(!c.send(text).contains("ERROR"), "{text}");
    }
    assert_eq!(c.send("select f(3)"), "f\n(3,)\n[SELECT 1]\n");
    let mut holder = c.another();
    for text in does {
        assert!(!holder.send(text).contains("ERROR"), "{text}");
    }
    let mut third = c.another();
    when_it_waits(&c.cluster, move || {
        for text in [
            "alter table other drop column c",
            "alter table other add column d int not null default 7",
            "alter table other alter column a type text",
        ] {
            let made = third.send(text);
            assert!(!made.contains("ERROR"), "{text}: {made}");
        }
        assert!(!holder.send(frees).contains("ERROR"));
    });
    assert_eq!(c.send("select f(4)"), "f\n(4,7)\n[SELECT 1]\n", "{waits}");
    let rows = "a|d\n3|7\n4|7\n[SELECT 2]\n";
    assert_eq!(c.send("select * from other"), rows);
    assert_eq!(c.another().send("select * from other"), rows);
}

#[test]
fn after_an_advisory_lock_a_statement_knows_what_changed() {
    let does = ["select pg_advisory_lock(7)"];
    check_after(&does, "perform pg_advisory_xact_lock(7)", "select pg_advisory_unlock(7)");
}

#[test]
fn after_a_row_a_statement_knows_what_changed() {
    check_after(&["begin", "update t set b = 'b'"], "update t set b = 'c' where a = 1", "commit");
}

#[test]
fn after_the_end_of_a_transaction_a_statement_knows_what_changed() {
    let waits = "insert into t values (k, 'c') on conflict (a) do nothing";
    check_after(&["begin", "insert into t values (4, 'b')"], waits, "rollback");
}

#[test]
fn after_the_lock_of_a_table_a_statement_knows_what_changed() {
    check_after(&["begin", "lock table t"], "perform from t", "commit");
}

/// What was planned before, and waits for a table that is changing, is planned again.
#[test]
fn what_is_kept_is_made_again_when_its_table_changed_while_it_waited() {
    for (makes, runs) in [
        ("prepare p (int) as insert into t (a) values ($1)", ["execute p (2)", "execute p (3)"]),
        (
            "create function g(int) returns void language sql \
             as 'insert into t (a) values ($1)'",
            ["select g(2)", "select g(3)"],
        ),
        (
            "create function g(k int) returns void language sql \
             begin atomic insert into t (a) values (k); end",
            ["select g(2)", "select g(3)"],
        ),
        (
            "create function g(k int) returns void language plpgsql \
             as 'begin insert into t (a) values (k); end'",
            ["select g(2)", "select g(3)"],
        ),
    ] {
        let mut c = Client::new();
        for text in ["create table t (a int, b text)", makes, runs[0]] {
            let made = c.send(text);
            assert!(!made.contains("ERROR"), "{text}: {made}");
        }
        let mut holder = c.another();
        for text in ["begin", "alter table t drop column b, add column d int default 7"] {
            assert!(!holder.send(text).contains("ERROR"), "{text}");
        }
        when_it_waits(&c.cluster, move || {
            assert_eq!(holder.send("commit"), "[COMMIT]\n");
        });
        let done = c.send(runs[1]);
        assert!(!done.contains("ERROR"), "{makes}: {done}");
        assert_eq!(c.send("select * from t"), "a|d\n2|7\n3|7\n[SELECT 2]\n", "{makes}");
    }
}
