//! Transactions of the clients on running nodes (008 FR-009, T016): what a transaction writes is seen whole, and only once it
//! commits, on any node; one that is undone leaves nothing; two that write one row conflict; one with nothing to say
//! keeps its heartbeat; one that writes more than a Raft entry holds commits at once; and one whose node dies holds
//! nobody.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
fn main() {
    cases::main();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod cases {
    use std::time::Duration;

    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_server::node::Node;
    use teseladb_server::procs::{NodeProc, start_self};

    use crate::common::{DataDir, READY, config, until};
    use crate::procs;
    use crate::rel_client::Client;

    pub fn main() {
        procs::main(
            &[
                (
                    "a_transaction_is_seen_whole_and_only_once_it_commits",
                    a_transaction_is_seen_whole_and_only_once_it_commits,
                ),
                (
                    "a_transaction_that_is_undone_leaves_nothing",
                    a_transaction_that_is_undone_leaves_nothing,
                ),
                (
                    "two_transactions_that_write_one_row_conflict",
                    two_transactions_that_write_one_row_conflict,
                ),
                (
                    "an_idle_transaction_keeps_beating_and_commits",
                    an_idle_transaction_keeps_beating_and_commits,
                ),
                (
                    "a_table_created_in_a_transaction_shows_with_its_commit",
                    a_table_created_in_a_transaction_shows_with_its_commit,
                ),
                (
                    "a_snapshot_given_to_another_session_sees_the_rows_of_its_time",
                    a_snapshot_given_to_another_session_sees_the_rows_of_its_time,
                ),
                (
                    "a_read_after_a_write_on_another_node_sees_it",
                    a_read_after_a_write_on_another_node_sees_it,
                ),
                (
                    "a_transaction_that_passes_one_entry_is_written_in_parts",
                    a_transaction_that_passes_one_entry_is_written_in_parts,
                ),
                (
                    "a_transaction_whose_node_dies_leaves_nothing_and_holds_nobody",
                    a_transaction_whose_node_dies_leaves_nothing_and_holds_nobody,
                ),
            ],
            &[("node", |a| config(a.join.clone()))],
        );
    }

    fn node() -> Node {
        let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
        assert!(node.wait_ready(READY));
        node
    }

    /// A node process of [`config`] joining `join`, ready.
    fn node_process(join: &[String]) -> NodeProc {
        let node = start_self("node", join, None, &[]);
        assert!(node.wait_ready(READY));
        node
    }

    fn a_transaction_is_seen_whole_and_only_once_it_commits() {
        let node = node();
        let (mut c, mut other) = (Client::of(&node), Client::of(&node));
        c.run("create table c (id int primary key, v int)");
        c.run("insert into c values (1, 10)");
        c.run("begin");
        c.run("insert into c values (10, 1)");
        c.run("update c set v = 7 where id = 1");
        // The transaction reads its own writes.
        assert_eq!(c.rows("select * from c order by id"), [["1", "7"], ["10", "1"]]);
        // Another client sees none of them, and does not wait.
        assert_eq!(other.rows("select * from c"), [["1", "10"]]);
        c.run("commit");
        assert_eq!(other.rows("select * from c order by id"), [["1", "7"], ["10", "1"]]);
        node.stop();
    }

    fn a_transaction_that_is_undone_leaves_nothing() {
        let node = node();
        let mut c = Client::of(&node);
        c.run("create table c (id int primary key)");
        c.run("begin");
        c.run("insert into c values (1)");
        c.run("rollback");
        assert!(c.rows("select * from c").is_empty());
        // After an error it takes no more statements, and its commit undoes it.
        c.run("begin");
        c.run("insert into c values (1)");
        assert!(c.attempt("insert into c values (1)").unwrap_err().starts_with("23505"));
        assert!(c.attempt("select 1").unwrap_err().starts_with("25P02"));
        c.run("commit");
        assert!(c.rows("select * from c").is_empty());
        node.stop();
    }

    fn two_transactions_that_write_one_row_conflict() {
        let node = node();
        let (mut a, mut b) = (Client::of(&node), Client::of(&node));
        a.run("create table c (id int primary key, v int)");
        a.run("insert into c values (1, 0)");
        for c in [&mut a, &mut b] {
            c.run("begin isolation level repeatable read");
            c.run("select * from c");
        }
        a.run("update c set v = 1");
        b.send("update c set v = 2");
        std::thread::sleep(Duration::from_millis(200));
        a.run("commit");
        // The second one waited for the first, and what it read is no longer so.
        assert!(b.rows_to_come().unwrap_err().starts_with("40001"));
        b.run("rollback");
        assert_eq!(b.one("select v from c"), "1");
        node.stop();
    }

    /// Between its statements a transaction keeps its heartbeat (008 FR-007): idle for longer than the
    /// five seconds after which the reaper aborts an abandoned one, it still commits.
    fn an_idle_transaction_keeps_beating_and_commits() {
        let node = node();
        let mut c = Client::of(&node);
        c.run("create table c (id int primary key)");
        c.run("begin");
        c.run("insert into c values (1)");
        std::thread::sleep(Duration::from_secs(7));
        c.run("commit");
        assert_eq!(c.one("select count(*) from c"), "1");
        node.stop();
    }

    /// A table a transaction creates (008 FR-014, T019): no other client sees it until the commit, which gives it
    /// its name with the transaction's rows; one that is undone leaves nothing behind.
    fn a_table_created_in_a_transaction_shows_with_its_commit() {
        const FRESH: &str = "select count(*) from fresh";
        let node = node();
        let (mut c, mut other) = (Client::of(&node), Client::of(&node));
        c.run("begin");
        c.run("create table fresh (id int primary key)");
        c.run("insert into fresh values (1)");
        assert!(other.attempt(FRESH).unwrap_err().starts_with("42P01"));
        c.run("commit");
        assert_eq!(other.one(FRESH), "1");
        c.run("begin");
        c.run("create table never (id int primary key)");
        c.run("rollback");
        assert_eq!(other.one("select to_regclass('never') is null"), "t");
        node.stop();
    }

    /// A snapshot that a session gives sees the rows as they were then (008 FR-012, T022), also in one that
    /// takes it after they changed.
    fn a_snapshot_given_to_another_session_sees_the_rows_of_its_time() {
        let node = node();
        let (mut c, mut other, mut writer) =
            (Client::of(&node), Client::of(&node), Client::of(&node));
        c.run("create table c (id int primary key, v int)");
        c.run("insert into c values (1, 1)");
        c.run("begin isolation level repeatable read");
        let id = c.one("select pg_export_snapshot()");
        writer.run("update c set v = 5");
        writer.run("insert into c values (2, 2)");
        other.run("begin isolation level repeatable read");
        other.run(&format!("set transaction snapshot '{id}'"));
        assert_eq!(other.rows("select * from c"), [["1", "1"]]);
        assert_eq!(c.rows("select * from c"), [["1", "1"]]);
        other.run("commit");
        assert_eq!(other.one("select sum(v) from c"), "7");
        node.stop();
    }

    /// A read on another node after a write was confirmed sees the write (008 FR-013, T020, T021).
    fn a_read_after_a_write_on_another_node_sees_it() {
        let first = node_process(&[]);
        let second = node_process(&[first.peer_addr().to_string()]);
        let (mut a, mut b) = (Client::of(&first), Client::of(&second));
        a.run("create table c (id int primary key)");
        for i in 0..20 {
            a.run(&format!("insert into c values ({i})"));
            let read = format!("select count(*) from c where id = {i}");
            assert_eq!(b.one(&read), "1", "write {i} unseen on the other node");
        }
        drop((a, b));
        assert!(second.stop().success());
        assert!(first.stop().success());
    }

    /// A statement whose rows pass a 64 MiB Raft entry (008 T036, FR-006; 005 FR-023) is written in several, all of them
    /// committed at once.
    fn a_transaction_that_passes_one_entry_is_written_in_parts() {
        const ROWS: usize = 5;
        const TEXT: usize = 15 << 20;
        const BIG: &str = "select count(*), coalesce(sum(length(f)), 0) from big";
        let node = node();
        let (mut c, mut other) = (Client::of(&node), Client::of(&node));
        c.run("create table big (id int primary key, f text)");
        // As they come: compressed, they would fit in one.
        c.run("alter table big alter column f set storage external");
        c.run("begin");
        c.run(&format!(
            "insert into big select i, repeat('x', {TEXT}) from generate_series(1, {ROWS}) i"
        ));
        assert_eq!(other.rows(BIG), [["0", "0"]]);
        c.run("commit");
        assert_eq!(other.rows(BIG), [[ROWS.to_string(), (ROWS * TEXT).to_string()]]);
        node.stop();
    }

    /// The node of an open transaction dies: what it wrote is never seen, and once its heartbeat is missed the rows it
    /// wrote are of whoever writes them next, on the nodes left (008 FR-007, FR-022). The one that comes back has nothing
    /// of it either.
    fn a_transaction_whose_node_dies_leaves_nothing_and_holds_nobody() {
        let first = node_process(&[]);
        let seed = vec![first.peer_addr().to_string()];
        let dir = DataDir::new("transactions-node-dies");
        let second = node_process(&seed);
        let mut third = start_self("node", &seed, Some(&dir.0), &[]);
        assert!(third.wait_ready(READY));
        until("three voters", || (first.view(READY)?.voters.len() == 3).then_some(()));
        let mut a = Client::of(&first);
        a.run("create table c (id int primary key, v int)");
        a.run("insert into c values (1, 1)");
        let mut lost = Client::of(&third);
        lost.run("begin");
        lost.run("update c set v = 9");
        lost.run("insert into c values (2, 9)");
        third.kill();
        drop(lost);
        let mut b = Client::of(&second);
        // The two left elect new leaders first: until then a statement may fail.
        until("the row of the transaction that died", || {
            a.attempt("update c set v = 2 where id = 1").ok()
        });
        until("the key that it wrote", || {
            b.attempt("insert into c values (2, 2) on conflict (id) do update set v = 2").ok()
        });
        for c in [&mut a, &mut b] {
            assert_eq!(c.rows("select * from c order by id"), [["1", "2"], ["2", "2"]]);
        }
        third.restart().unwrap();
        assert!(third.wait_ready(READY));
        assert_eq!(Client::of(&third).one("select sum(v) from c"), "4");
        drop((a, b));
        for node in [third, second, first] {
            assert!(node.stop().success());
        }
    }
}
