//! The workers of the subscriptions, one after another as the test runs them: the publisher is at the end of a wire in
//! memory. The messages are those of the reference.

use teseladb_rel_core::Oid;
use teseladb_rel_core::remote::Network;
use teseladb_rel_session::logical::apply::{self, launcher::Launcher};
use teseladb_rel_session::logical::position;
use teseladb_rel_session::logical::workers::{Applying, Job, Work};
use teseladb_rel_session::node::{Kind, Peers as _};
use teseladb_rel_txn::port::Cluster as _;

use crate::core::Coming;
use crate::sender::check;
use crate::statements::Client;
use crate::subscription::both;

/// The states of the copy of a table.
const CATCHUP: u8 = b'c';
const SYNCWAIT: u8 = b'w';
/// When the worker that applies would say up to where a copy has to go, in microseconds from its start.
const TURN: i64 = 1_500_000;

/// A session that is a worker.
pub fn worker(here: &mut Client, job: &Job) -> Client {
    let mut c = here.another();
    // It reaches the same publisher.
    let network = here.session.slot::<Network>().0.clone();
    c.session.slot::<Network>().0 = network;
    c.nodes.note(c.backend(), &mut |a| {
        a.kind = Kind::Applier;
        let (subscription, work) = (job.subscription, job.work);
        a.applying = Some(Applying { subscription, work, ..Applying::default() });
    });
    c
}

/// Runs a worker to its end and gives what it left in the log.
pub fn work(mut c: Client, job: &Job) -> Vec<String> {
    apply::run(&mut c.session, job);
    c.nodes.note(c.backend(), &mut |a| a.applying = None);
    c.port.logged.take()
}

/// What was asked to start since the last time.
pub fn asked(here: &Client) -> Vec<Job> {
    here.nodes.2.borrow_mut().drain(..).collect()
}

/// The worker that a turn of who starts them asks for.
pub fn look(here: &mut Client, launcher: &mut Launcher) -> Vec<Job> {
    // The one before ended some time ago.
    here.port.rest(10_000_000);
    launcher.look(&mut here.session).expect("a look");
    asked(here)
}

/// Copies a table as if the worker that applies were there, which has it go up to now.
fn copy(here: &mut Client, job: &Job) -> Vec<String> {
    let apply = Job { work: Work::Apply, ..job.clone() };
    let _applying = worker(here, &apply);
    let c = worker(here, job);
    let (nodes, cluster, backend) = (c.nodes.clone(), c.cluster.clone(), c.backend());
    let turn = move || {
        let end = position(cluster.now());
        nodes.note(backend, &mut |a| {
            let of = a.applying.as_mut().expect("a worker");
            assert_eq!(of.state, SYNCWAIT);
            (of.state, of.at) = (CATCHUP, end);
        });
    };
    c.port.coming.borrow_mut().push_back((TURN, Coming::Run(Box::new(turn))));
    let said = work(c, job);
    _applying.nodes.note(_applying.backend(), &mut |a| a.applying = None);
    said
}

#[test]
fn a_table_is_copied_and_then_follows_the_changes_of_its_publisher() {
    let (mut there, mut here, _) = both();
    for text in [
        "create table t (a int primary key, b text)",
        "insert into t values (1, 'one'), (2, 'two')",
        "create publication p for table t",
    ] {
        there.send(text);
    }
    let states = "select srrelid::regclass, srsubstate from pg_subscription_rel";
    let rows = "select * from t order by a";
    check(
        &mut here,
        &[
            ("create table t (a int primary key, b text)", "*"),
            ("create subscription s connection 'host=a' publication p", "*"),
        ],
    );
    let mut launcher = Launcher::default();
    let jobs = look(&mut here, &mut launcher);
    let [apply] = &jobs[..] else { panic!("{jobs:?}") };
    assert_eq!(apply.work, Work::Apply);
    // The worker that applies asks for the one that copies.
    let said = work(worker(&mut here, apply), apply);
    assert_eq!(
        said,
        [
            "logical replication apply worker for subscription \"s\" has started",
            "data stream from publisher has ended",
        ]
    );
    let jobs = asked(&here);
    let [table] = &jobs[..] else { panic!("{jobs:?}") };
    assert!(matches!(table.work, Work::Table(_)));

    let started =
        "logical replication table synchronization worker for subscription \"s\", table \"t\" has";
    let said = copy(&mut here, table);
    assert_eq!(said.last(), Some(&format!("{started} finished")), "{said:?}");
    assert_eq!(said[0], format!("{started} started"));
    check(
        &mut here,
        &[(rows, "a|b\n1|one\n2|two\n[SELECT 2]"), (states, "srrelid|srsubstate\nt|s\n[SELECT 1]")],
    );
    assert_eq!(
        there.send("select slot_name from pg_get_replication_slots()"),
        "slot_name\ns\n[SELECT 1]\n"
    );

    for text in [
        "update t set b = 'uno' where a = 1",
        "delete from t where a = 2",
        "insert into t values (3, null)",
        "update t set a = 4 where a = 3",
    ] {
        there.send(text);
    }
    let jobs = look(&mut here, &mut launcher);
    work(worker(&mut here, &jobs[0]), &jobs[0]);
    check(
        &mut here,
        &[
            (rows, "a|b\n1|uno\n4|null\n[SELECT 2]"),
            (states, "srrelid|srsubstate\nt|r\n[SELECT 1]"),
        ],
    );
    // What was applied does not come again, and an emptied table is emptied here.
    there.send("truncate t; insert into t values (5, 'five')");
    let jobs = look(&mut here, &mut launcher);
    let said = work(worker(&mut here, &jobs[0]), &jobs[0]);
    assert_eq!(said.len(), 2, "{said:?}");
    check(&mut here, &[(rows, "a|b\n5|five\n[SELECT 1]")]);
}

/// A subscription to a table with a key and no copy, with the options given.
pub fn following(with: &str) -> (Client, Client) {
    let table = ["create table t (a int primary key, b text)"];
    joined(&table, &table, with)
}

/// The same with the tables of each side.
pub fn joined(theirs: &[&str], ours: &[&str], with: &str) -> (Client, Client) {
    let (mut there, mut here, _) = both();
    for text in theirs {
        there.send(text);
    }
    there.send("create publication p for table t with (publish_via_partition_root)");
    for text in ours {
        here.send(text);
    }
    let create = format!(
        "create subscription s connection 'host=a' publication p with (copy_data = false{with})"
    );
    let made = here.send(&create);
    assert!(made.ends_with("[CREATE SUBSCRIPTION]\n"), "{made}");
    (there, here)
}

#[test]
fn a_transaction_that_fails_is_tried_again_or_skipped() {
    let (mut there, mut here) = following("");
    let rows = "select * from t order by a";
    here.send("insert into t values (1, 'here')");
    there.send("insert into t values (1, 'there')");
    there.send("insert into t values (2, 'two')");
    let mut launcher = Launcher::default();
    let jobs = look(&mut here, &mut launcher);
    let said = work(worker(&mut here, &jobs[0]), &jobs[0]);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[1], "conflict detected on relation \"public.t\": conflict=insert_exists");
    check(&mut here, &[(rows, "a|b\n1|here\n[SELECT 1]")]);
    // It goes on once the row is not there.
    here.send("delete from t");
    let jobs = look(&mut here, &mut launcher);
    work(worker(&mut here, &jobs[0]), &jobs[0]);
    check(&mut here, &[(rows, "a|b\n1|there\n2|two\n[SELECT 2]")]);
    let counts = "select apply_error_count, sync_table_error_count from pg_stat_subscription_stats";
    check(&mut here, &[(counts, "apply_error_count|sync_table_error_count\n1|0\n[SELECT 1]")]);
}

#[test]
fn the_columns_that_the_publisher_does_not_have_take_their_default() {
    let (mut there, mut here) = following("");
    here.send("create sequence n");
    here.send("alter table t add c interval default make_interval(days => 2), add d int default nextval('n')");
    there.send("insert into t values (1, 'one'), (2, 'two')");
    let jobs = look(&mut here, &mut Launcher::default());
    let said = work(worker(&mut here, &jobs[0]), &jobs[0]);
    assert_eq!(said.len(), 2, "{said:?}");
    let rows = "a|b|c|d\n1|one|2 days|1\n2|two|2 days|2\n[SELECT 2]";
    check(&mut here, &[("select * from t order by a", rows)]);
}

#[test]
fn a_subscription_can_be_disabled_by_an_error() {
    let (mut there, mut here) = following(", disable_on_error");
    here.send("insert into t values (1, 'here')");
    there.send("insert into t values (1, 'there')");
    let mut launcher = Launcher::default();
    let jobs = look(&mut here, &mut launcher);
    let said = work(worker(&mut here, &jobs[0]), &jobs[0]);
    assert_eq!(
        said.last().map(String::as_str),
        Some("subscription \"s\" has been disabled because of an error")
    );
    check(&mut here, &[("select subenabled from pg_subscription", "subenabled\nf\n[SELECT 1]")]);
    assert_eq!(look(&mut here, &mut launcher), []);
}

#[test]
fn a_row_that_is_not_here_is_told_and_the_rest_goes_on() {
    let (mut there, mut here) = following("");
    there.send("insert into t values (1, 'one')");
    let mut launcher = Launcher::default();
    let jobs = look(&mut here, &mut launcher);
    work(worker(&mut here, &jobs[0]), &jobs[0]);
    here.send("delete from t");
    there.send("update t set b = 'uno'");
    there.send("delete from t");
    there.send("insert into t values (2, 'two')");
    let jobs = look(&mut here, &mut launcher);
    let said = work(worker(&mut here, &jobs[0]), &jobs[0]);
    assert_eq!(
        said[1..3],
        [
            "conflict detected on relation \"public.t\": conflict=update_missing",
            "conflict detected on relation \"public.t\": conflict=delete_missing",
        ]
    );
    check(&mut here, &[("select a from t", "a\n2\n[SELECT 1]")]);
}

#[test]
fn the_workers_tell_how_far_they_are() {
    let (_, mut here, _) = both();
    let all = "select subid, relid, pid = PID as its, leader_pid, received_lsn, last_msg_send_time is null as none, latest_end_lsn, worker_type from pg_stat_get_subscription(ID)";
    let job = |subscription, work| Job { database: Oid(5), owner: Oid(10), subscription, work };
    let apply = worker(&mut here, &job(Oid(7), Work::Apply));
    let table = worker(&mut here, &job(Oid(7), Work::Table(Oid(9))));
    let other = worker(&mut here, &job(Oid(8), Work::Sequences));
    apply.nodes.note(apply.backend(), &mut |a| {
        let of = a.applying.as_mut().expect("a worker");
        (of.last, of.sent, of.received, of.reply, of.replied) = (0x20, 1, 2, 0x10, 1);
    });
    let names = "subid|relid|its|leader_pid|received_lsn|none|latest_end_lsn|worker_type\n";
    let mut ask = |id: &str, of: &Client| {
        here.send(&all.replace("PID", &of.backend().to_string()).replace("ID", id))
    };
    assert_eq!(
        ask("8", &other),
        format!("{names}8|null|t|null|null|t|null|sequence synchronization\n[SELECT 1]\n")
    );
    let every = ask("null", &apply);
    assert!(every.contains("7|null|t|null|0/00000020|f|0/00000010|apply\n"), "{every}");
    assert!(every.contains("7|9|f|null|null|t|null|table synchronization\n"), "{every}");
    assert!(every.ends_with("[SELECT 3]\n"), "{every}");
    assert_eq!(ask("6", &table), format!("{names}[SELECT 0]\n"));
}
