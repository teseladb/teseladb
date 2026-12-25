//! Which snapshots an index has all the rows of.

use crate::statements::Client;

/// Whether an index serves what the next statement of a session sees.
fn serves(c: &mut Client, index: &str) -> bool {
    let answer = c.send(&format!("select '{index}'::regclass::oid"));
    let oid = answer.lines().nth(1).and_then(|line| line.parse().ok());
    let oid = teseladb_rel_core::Oid(oid.unwrap_or_else(|| panic!("{index}: {answer}")));
    let alone = c.session.txn().depth(&mut c.session) == 0;
    if alone {
        c.send("begin");
    }
    let s = &mut c.session;
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s).expect("a snapshot");
    txn.push_snapshot(s, snapshot);
    let rel = s.relation(oid).expect("the index");
    let found = s.store().index_serves(s, &rel).expect("an answer");
    txn.pop_snapshot(s);
    if alone {
        c.send("commit");
    }
    found
}

fn run(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
}

const STILL: &str = "begin isolation level repeatable read";

#[test]
fn an_index_does_not_serve_a_snapshot_from_before_it_was_filled() {
    let changes = [
        "create index t_c on t (n)",
        "reindex index t_n",
        "reindex table t",
        "alter table t alter n type bigint",
        "alter table t add primary key (id)",
        "truncate t",
    ];
    for change in changes {
        let mut c = Client::new();
        let made = ["create table t (id int not null, n int)", "create index t_n on t (n)"];
        run(&mut c, &made);
        run(&mut c, &["insert into t select i, i from generate_series(1, 20) i"]);
        let (mut before, mut after) = (c.another(), c.another());
        run(&mut before, &[STILL, "select 1"]);
        let index = if change.starts_with("create") { "t_c" } else { "t_n" };
        if index == "t_n" {
            assert!(serves(&mut before, index), "{change}");
        }
        run(&mut c, &[change]);
        assert!(!serves(&mut before, index), "{change}");
        // The other index is still whole.
        if index == "t_c" {
            assert!(serves(&mut before, "t_n"));
        }
        run(&mut after, &[STILL, "select 1"]);
        // What only changes the rows of the catalogs does not make it younger.
        run(&mut c, &["insert into t values (100, 100)", "analyze t"]);
        for session in [&mut after, &mut c] {
            assert!(serves(session, index), "{change}");
        }
        run(&mut before, &["commit"]);
        assert!(serves(&mut before, index), "{change}");
    }
}

#[test]
fn the_index_a_transaction_makes_serves_it() {
    let mut c = Client::new();
    run(&mut c, &["create table t (id int primary key, n int)", "insert into t values (1, 1)"]);
    let mut other = c.another();
    run(&mut c, &["begin", "create index t_n on t (n)"]);
    assert!(serves(&mut c, "t_n"));
    run(&mut c, &["rollback", STILL, "select 1"]);
    // The one whose entries are the rows has them always.
    assert!(serves(&mut c, "t_pkey"));
    // At a moment before the index there can be rows that it does not have.
    run(&mut other, &["update t set n = 2"]);
    run(&mut c, &["create index t_n on t (n)"]);
    assert!(!serves(&mut c, "t_n"));
    run(&mut c, &["create table u (n int)", "create index u_n on u (n)"]);
    assert!(serves(&mut c, "u_n"));
    run(&mut c, &["commit"]);
    for session in [&mut c, &mut other] {
        assert!(serves(session, "t_n"));
    }
}

#[test]
fn an_index_made_without_stopping_the_table_serves_when_it_is_valid() {
    let mut c = Client::new();
    run(&mut c, &["create table t (n int)", "insert into t values (1), (2)"]);
    run(&mut c, &["create index concurrently t_n on t (n)"]);
    assert!(serves(&mut c, "t_n"));
    run(&mut c, &["reindex index concurrently t_n"]);
    assert!(serves(&mut c, "t_n"));
    run(&mut c, &["create temp table x (n int)", "create index x_n on x (n)"]);
    assert!(serves(&mut c, "x_n"));
    assert!(serves(&mut c, "pg_class_oid_index"));
}

/// A primary key puts the rows in its order, and in the reference they do not move: who looks at an earlier moment has to
/// see them all the same.
#[test]
fn a_snapshot_from_before_a_primary_key_sees_the_rows() {
    let mut c = Client::new();
    let long = "repeat('x', 5000)";
    let made = [
        "create table t (id int not null, n int, c text)",
        "create index t_n on t (n)",
        &format!("insert into t select 6 - i, i, i || {long} from generate_series(1, 5) i"),
    ];
    run(&mut c, &made);
    let (mut before, mut writer) = (c.another(), c.another());
    for session in [&mut before, &mut writer] {
        run(session, &[STILL, "select 1"]);
    }
    run(&mut c, &["alter table t add primary key (id)", "update t set n = 50 where id = 1"]);
    run(&mut c, &["delete from t where id = 2", "insert into t values (9, 9)"]);
    let read = "select string_agg(id || ':' || n || length(c), ' ' order by id) as rows from t";
    for text in [read, &format!("{read} where n > 0"), &format!("{read} where id > 0")] {
        let answer = before.send(text);
        assert_eq!(answer, "rows\n1:55001 2:45001 3:35001 4:25001 5:15001\n[SELECT 1]\n", "{text}");
    }
    // It cannot change a row that is no longer there, and says so.
    let refused = "ERROR: could not serialize access due to concurrent update\n";
    assert_eq!(writer.send("update t set n = 0 where n = 3"), refused);
    run(&mut before, &["commit"]);
    assert_eq!(before.send("select id from t order by id"), "id\n1\n3\n4\n5\n9\n[SELECT 5]\n");
}

#[test]
fn a_transaction_that_looks_at_an_earlier_moment_does_not_order_rows_changed_since() {
    let mut c = Client::new();
    run(&mut c, &["create table t (id int not null)", "insert into t values (1), (2)"]);
    let mut other = c.another();
    run(&mut c, &[STILL, "select 1"]);
    run(&mut c, &["alter table t add primary key (id)"]);
    assert_eq!(c.send("select id from t order by id"), "id\n1\n2\n[SELECT 2]\n");
    run(&mut c, &["rollback", STILL, "select 1"]);
    run(&mut other, &["delete from t where id = 1"]);
    let refused = "ERROR: could not serialize access due to concurrent update\n";
    assert_eq!(c.send("alter table t add primary key (id)"), refused);
}

/// What the reference writes again without taking anything from an earlier snapshot.
#[test]
fn a_snapshot_from_before_a_table_is_compacted_sees_the_rows() {
    let changes = ["cluster t using t_n", "repack t", "repack t using index t_n", "vacuum full t"];
    for change in changes {
        let mut c = Client::new();
        run(&mut c, &["create table t (id int primary key, n int)", "create index t_n on t (n)"]);
        run(&mut c, &["insert into t select i, -i from generate_series(1, 5) i"]);
        let mut before = c.another();
        run(&mut before, &[STILL, "select 1"]);
        run(&mut c, &[change, "delete from t where id < 5"]);
        for condition in ["", " where n < 0", " where id > 0"] {
            let read = format!("select count(*) as n, sum(n) as total from t{condition}");
            let answer = before.send(&read);
            assert_eq!(answer, "n|total\n5|-15\n[SELECT 1]\n", "{change}: {read}");
        }
        run(&mut before, &["update t set n = 0 where id = 5", "commit"]);
        assert_eq!(c.send("select id, n from t"), "id|n\n5|0\n[SELECT 1]\n", "{change}");
    }
}
