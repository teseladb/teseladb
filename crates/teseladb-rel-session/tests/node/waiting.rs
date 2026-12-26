//! A session that waits for the lock of another does not stop that one from changing the schema.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_catalog::lease::Host;
use teseladb_rel_session::node::{Ask, activity};
use teseladb_rel_txn::port::Cluster;
use teseladb_sqlwire::rel::frame::Message;

use crate::core::Coming;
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

/// Who waited for a row that was removed has nothing: a row with the same key is added without waiting for its end.
#[test]
fn a_row_removed_while_others_waited_for_it_is_held_by_nobody() {
    let mut c = Client::new();
    c.send("create table k (a int primary key, b text); insert into k values (1, 'a')");
    let (mut remover, mut third) = (c.another(), c.another());
    assert_eq!(remover.send("begin; delete from k"), "[BEGIN]\n[DELETE 1]\n");
    when_it_waits(&c.cluster, move || assert_eq!(remover.send("commit"), "[COMMIT]\n"));
    let begins = "begin; select * from k where a = 1 for update";
    assert_eq!(c.send(begins), "[BEGIN]\na|b\n[SELECT 0]\n");
    when_it_waits(&third.cluster, || panic!("it waits for a row that is not there"));
    assert_eq!(third.send("insert into k values (1, 'b')"), "[INSERT 0 1]\n");
    assert_eq!(c.send("select b from k; commit"), "b\nb\n[SELECT 1]\n[COMMIT]\n");
}

/// The write of a row asks for it with what was read: while another one changes it, it waits, and it starts again from what
/// that one left.
#[test]
fn a_write_of_a_row_that_others_change_starts_again_from_what_they_left() {
    let cases = [
        (
            "update k set n = n + 10",
            "update k set n = n + 1 where a = 1 returning n",
            "n\n21\n[UPDATE 1]\n",
        ),
        ("update k set n = n + 10", "delete from k where a = 1 returning n", "n\n20\n[DELETE 1]\n"),
        ("update k set n = 0", "update k set n = n + 1 where n = 10", "[UPDATE 0]\n"),
        ("update k set n = 0", "delete from k where n = 10", "[DELETE 0]\n"),
        ("delete from k", "update k set n = n + 1", "[UPDATE 0]\n"),
        (
            "update k set a = 5",
            "update k set n = n + 1 where n = 10 returning a, n",
            "a|n\n5|11\n[UPDATE 1]\n",
        ),
        // Both leave the same value in a unique index: the row is waited for, not the value.
        ("update k set u = 7", "update k set u = 7 where a = 1 returning u", "u\n7\n[UPDATE 1]\n"),
        (
            "update k set n = n + 10",
            "insert into k values (1, 5, 5) on conflict (a) do update set n = k.n + excluded.n returning n",
            "n\n25\n[INSERT 0 1]\n",
        ),
        (
            "update k set n = n + 10",
            "select n from k where a = 1 for update",
            "n\n20\n[SELECT 1]\n",
        ),
    ];
    for (does, waits, answer) in cases {
        let mut c = Client::new();
        c.send("create table k (a int primary key, n int, u int unique)");
        c.send("insert into k values (1, 10, 1)");
        let mut other = c.another();
        assert!(!other.send(&format!("begin; {does}")).contains("ERROR"), "{does}");
        when_it_waits(&c.cluster, move || assert_eq!(other.send("commit"), "[COMMIT]\n"));
        assert_eq!(c.send(waits), answer, "{does}; {waits}");
        let mut third = c.another();
        when_it_waits(&third.cluster, || panic!("it waits for a row that nobody has"));
        assert!(!third.send("update k set n = 1; delete from k").contains("ERROR"));
    }
}

/// Who loses a row to another one hears what that one left, and asks for the row by it: the row is free meanwhile, and the
/// others wait for as long as that takes.
#[test]
fn a_write_that_waited_for_a_row_does_not_read_it_again() {
    let mut c = Client::new();
    c.send("create table k (a int primary key, n int)");
    c.send("insert into k select i, 0 from generate_series(1, 1000) i");
    c.send("analyze k");
    let text = "update k set n = n + 1 where a = 1";
    let mut other = c.another();
    // What the first ones look for is in memory then.
    for _ in 0..2 {
        c.send(text);
        other.send(text);
    }
    other.send(&format!("begin; {text}"));
    let cluster = c.cluster.clone();
    when_it_waits(&c.cluster, move || {
        assert_eq!(other.send("commit"), "[COMMIT]\n");
        cluster.heard();
    });
    assert_eq!(c.send(text), "[UPDATE 1]\n");
    let asked: Vec<_> = c.cluster.heard().into_iter().map(|(kind, _)| kind).collect();
    let of_the_row = |kind: &&str| ["peek", "scan", "lock", "write"].contains(kind);
    let of_the_row: Vec<_> = asked.into_iter().filter(of_the_row).collect();
    assert_eq!(of_the_row, ["write", "lock", "write"]);
    assert_eq!(c.send("select n from k where a = 1"), "n\n6\n[SELECT 1]\n");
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

/// `REASSIGN OWNED` locks a tablespace before its row, so who removes it waits and there is no deadlock.
#[test]
fn a_tablespace_that_changes_owner_is_locked_before_its_row() {
    let mut c = Client::new();
    c.send("set allow_in_place_tablespaces = true; create role giver");
    c.send("create tablespace room owner giver location ''");
    let mut other = c.another();
    let gives = "begin; reassign owned by giver to current_user";
    assert_eq!(other.send(gives), "[BEGIN]\n[REASSIGN OWNED]\n");
    when_it_waits(&c.cluster, move || {
        let makes = "create table t (a int) partition by range (a) tablespace room; commit";
        assert_eq!(other.send(makes), "[CREATE TABLE]\n[COMMIT]\n");
    });
    let given = c.send("drop tablespace room");
    let wrong = "ERROR: tablespace \"room\" cannot be dropped because some objects depend on it";
    assert!(given.starts_with(wrong), "{given}");
}

/// Another session that changes the schema as many times as there are changes, and none of them waits.
fn changes(mut other: Client) -> impl FnOnce() + 'static {
    move || {
        for text in CHANGES {
            let before = other.cluster.now().physical;
            let made = other.send(text);
            assert!(!made.contains("ERROR"), "{text}: {made}");
            let took = other.cluster.now().physical - before;
            assert!(took < SOON_MS, "{text}: {took}");
        }
    }
}

fn with_tables() -> Client {
    let mut c = Client::new();
    for text in ["create table t (a int, b text)", "create table other (a int)"] {
        assert!(!c.send(text).contains("ERROR"), "{text}");
    }
    c
}

/// Leaves something for the next time the session waits.
fn meanwhile(c: &Client, run: impl FnOnce() + 'static) {
    c.port.coming.borrow_mut().push_back((0, Coming::Run(Box::new(run))));
}

#[test]
fn whoever_sleeps_holds_no_change_back() {
    let mut c = with_tables();
    meanwhile(&c, changes(c.another()));
    assert_eq!(c.send("select count(*), pg_sleep(1) from t"), "count|pg_sleep\n0|\n[SELECT 1]\n");
    assert!(c.port.coming.borrow().is_empty());
    assert_eq!(c.send("select b from other"), "b\n[SELECT 0]\n");
}

/// The sessions of two nodes, each with its own memory. The core of the one that sleeps is told of each change.
#[test]
fn whoever_sleeps_holds_no_change_of_another_node_back() {
    let mut c = with_tables();
    let (mut far, mut own) = (c.elsewhere(), c.another());
    meanwhile(&c, move || {
        for text in CHANGES {
            let database = own.session.database;
            let leases = own.core.leases();
            let next = leases.host.committed(&mut own.session, database).unwrap() + 1;
            leases.told(&mut own.session, &Ask::Changing(database, next)).unwrap();
            let before = far.cluster.now().physical;
            let made = far.send(text);
            assert!(!made.contains("ERROR"), "{text}: {made}");
            let took = far.cluster.now().physical - before;
            assert!(took < SOON_MS, "{text}: {took}");
        }
    });
    assert_eq!(c.send("select count(*), pg_sleep(1) from t"), "count|pg_sleep\n0|\n[SELECT 1]\n");
    assert!(c.port.coming.borrow().is_empty());
}

#[test]
fn a_copy_that_waits_for_its_client_holds_no_change_back() {
    let mut c = with_tables();
    meanwhile(&c, changes(c.another()));
    let says = |tag, body: &[u8]| (0, Coming::Message(Message { tag, body: body.to_vec() }));
    c.port.coming.borrow_mut().extend([says(b'd', b"1\ta\n2\tb\n"), says(b'c', b"")]);
    assert_eq!(c.send("copy t from stdin"), "[COPY 2]\n");
    assert_eq!(c.send("select * from t"), "a|b\n1|a\n2|b\n[SELECT 2]\n");
}

/// The client can wait for another before it takes what it is sent.
#[test]
fn a_client_that_does_not_read_holds_no_change_back() {
    let mut c = with_tables();
    c.send("insert into t select g, repeat('x', 100) from generate_series(1, 200) g");
    let changed = changes(c.another());
    c.port.when_sent.replace(Some(Box::new(changed)));
    assert!(c.send("select * from t").ends_with("[SELECT 200]\n"));
    assert!(c.port.when_sent.borrow().is_none());
}

/// Who fills an index waits for a row without holding others: whoever has that one can go on to them.
#[test]
fn an_index_made_online_holds_no_row_while_it_waits_for_another() {
    let mut c = Client::new();
    c.send(
        "create table t (a int primary key, n int); insert into t values (1, 1), (2, 2), (3, 3)",
    );
    let mut holder = c.another();
    holder.send("begin; select from t where a = 2 for update");
    when_it_waits(&c.cluster, move || {
        assert_eq!(holder.send("update t set n = 10 where a = 1"), "[UPDATE 1]\n");
        assert_eq!(holder.send("update t set n = 30 where a = 3"), "[UPDATE 1]\n");
        assert_eq!(holder.send("commit"), "[COMMIT]\n");
    });
    assert_eq!(c.send("create index concurrently i on t (n)"), "[CREATE INDEX]\n");
    let read = "set enable_seqscan = off; select n from t where n > 0 order by n";
    assert_eq!(c.send(read), "[SET]\nn\n2\n10\n30\n[SELECT 3]\n");
}

/// Nor while it waits for whoever is writing a value that one of its rows has.
#[test]
fn a_unique_index_made_online_holds_no_row_while_it_waits_for_a_value() {
    const LATER_MS: u64 = 300;
    let whole = "[CREATE INDEX]\n";
    let repeated = "ERROR: could not create unique index \"i\" (Key (n)=(2) is duplicated.)";
    for (ends, answer) in [("rollback", whole), ("commit", repeated)] {
        let mut c = Client::new();
        c.send("create table t (a int primary key, n int); insert into t values (1, 1), (2, 2)");
        let (mut first, mut holder) = (c.another(), c.another());
        first.send("begin; select from t where a = 1 for update");
        let cluster = c.cluster.clone();
        when_it_waits(&c.cluster, move || {
            let added = holder.send("begin; insert into t values (3, 2)");
            assert_eq!(added, "[BEGIN]\n[INSERT 0 1]\n");
            assert_eq!(first.send("commit"), "[COMMIT]\n");
            let waits = cluster.clone();
            cluster.later(LATER_MS, move || {
                assert!(waits.is_waiting(), "it waits for the value");
                let taken = holder.send("select from t where a = 2 for update");
                assert!(!taken.contains("ERROR"), "{taken}");
                assert!(!holder.send(ends).contains("ERROR"));
            });
        });
        let made = c.send("create unique index concurrently i on t (n)");
        assert!(made.starts_with(answer), "{ends}: {made}");
    }
}

#[test]
fn the_log_knows_what_each_session_runs() {
    let mut c = Client::new();
    let mut far = c.elsewhere();
    c.send("select 1");
    far.send("set track_activities = off");
    let asked = [far.backend(), c.backend(), 7];
    let texts = ["<command string not enabled>", "select 1", "<backend information not available>"];
    let running = activity::statements(&c.nodes, &asked);
    assert!(
        running.iter().map(|(n, t)| (*n, t.as_str())).eq(asked.into_iter().zip(texts)),
        "{running:?}"
    );
}
