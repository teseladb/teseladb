//! When the plans a session keeps are made again.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::increment;
use teseladb_rel_core::Oid;
use teseladb_rel_core::plans::PlanResets;

use crate::statements::{Client, when_it_waits};

/// Adds a role, for which there is no command yet.
fn role(c: &mut Client, oid: Oid, name: &str) {
    assert_eq!(c.send("begin"), "[BEGIN]\n");
    let role = PgAuthid { oid, rolname: name.into(), rolinherit: true, ..PgAuthid::default() };
    let s = &mut c.session;
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s).expect("a snapshot");
    txn.push_snapshot(s, snapshot);
    s.catalog().insert(s, PgAuthid::CATALOG, role.row()).expect("a role");
    increment(s).expect("another version");
    txn.pop_snapshot(s);
    assert_eq!(c.send("commit"), "[COMMIT]\n");
}

/// What the reference answers with `"$user", public` as the path: the names are looked for again when the role changes.
#[test]
fn a_kept_plan_reads_the_table_of_the_schema_of_the_role() {
    let mut c = Client::new();
    role(&mut c, Oid(20_100), "ana");
    let made = [
        "create schema ana authorization ana",
        "create table public.t (a text)",
        "insert into public.t values ('public')",
        "create table ana.t (a text)",
        "insert into ana.t values ('ana')",
        "grant select on public.t, ana.t to ana",
        "create function f() returns text language sql volatile as 'select a from t'",
        "prepare p as select a from t",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    assert_eq!(c.send("show search_path"), "search_path\n\"$user\", public\n[SHOW]\n");
    let mut wrong = Vec::new();
    for (change, read) in
        [("reset role", "public"), ("set role ana", "ana"), ("reset role", "public")]
    {
        c.send(change);
        let calls = [("execute p", "a"), ("select f()", "f")];
        for (text, column) in calls {
            let answer = c.send(text);
            if answer != format!("{column}\n{read}\n[SELECT 1]\n") {
                wrong.push(format!("{change}; {text}: {answer}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn discarding_the_plans_makes_the_kept_ones_again() {
    let mut c = Client::new();
    let resets = |c: &mut Client| c.session.slot::<PlanResets>().0;
    let before = resets(&mut c);
    assert_eq!(c.send("discard plans"), "[DISCARD PLANS]\n");
    assert_eq!(resets(&mut c), before + 1);
    assert_eq!(c.send("discard all"), "[DISCARD ALL]\n");
    assert!(resets(&mut c) > before + 1);
}

/// Between its plan and its rows a statement keeps the indexes it reads by, also when the plan is new: another session makes
/// none of them again until the transaction ends. The answers are those of the reference.
#[test]
fn an_index_is_not_made_again_between_the_plan_and_its_rows() {
    let mut c = Client::new();
    for text in [
        "create table lk (a int, b int)",
        "insert into lk values (1, 1), (2, 2)",
        "create index lk_a on lk (a)",
        "set enable_seqscan = off",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    for level in ["read committed", "repeatable read"] {
        c.send(&format!("begin isolation level {level}"));
        assert_eq!(c.message(b'P', b"\0select a, b from lk where a = 2\0\0\0"), "");
        assert_eq!(c.message(b'B', &[0; 8]), "");
        let mut other = c.another();
        let (ended, cluster) = (Rc::new(RefCell::new(None)), other.cluster.clone());
        let kept = ended.clone();
        when_it_waits(&cluster, move || {
            let rows = c.message(b'E', &[0; 5]) + &c.message(b'S', b"");
            assert_eq!(rows, "2|2\n[SELECT 1]\n", "{level}");
            assert_eq!(c.send("commit"), "[COMMIT]\n");
            kept.replace(Some(c));
        });
        assert_eq!(other.send("reindex index lk_a"), "[REINDEX]\n");
        c = ended.take().expect("the other session waits");
    }
}
