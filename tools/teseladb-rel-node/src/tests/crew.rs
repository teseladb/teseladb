//! The statements whose work several sessions share.

use std::time::{Duration, Instant};

use super::{Client, message};

/// How long something is waited for.
const PATIENCE: Duration = Duration::from_secs(60);

/// A client whose statements have two workers, and a table with the numbers up to a thousand.
fn with_workers() -> Client {
    let mut c = Client::new();
    c.run("create table t (n int) with (parallel_workers = 2)");
    c.run("insert into t select generate_series(1, 1000)");
    share(&mut c);
    c
}

/// The workers of a client do all the work.
fn share(c: &mut Client) {
    c.run("set parallel_setup_cost = 0");
    c.run("set parallel_tuple_cost = 0");
    c.run("set min_parallel_table_scan_size = 0");
    c.run("set parallel_leader_participation = off");
}

/// Waits until a query gives a row.
fn wait_for(c: &mut Client, query: &str, row: &str) {
    let start = Instant::now();
    loop {
        let seen = c.send(query);
        if seen == format!("{row}\n") {
            return;
        }
        assert!(start.elapsed() < PATIENCE, "{query}: {seen}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const WORKERS: &str =
    "select count(*) from pg_stat_activity where backend_type = 'parallel worker'";
/// It takes ten seconds between two workers.
const SLOW: &str = "select count(*) from t where pg_sleep(0.02)::text = ''";

/// The workers of the statement of another session are there, and then they are not.
fn come_and_go(watcher: &mut Client, leader: &str, stop: impl FnOnce(&mut Client)) {
    wait_for(watcher, &format!("{WORKERS} and leader_pid = {leader}"), "2");
    stop(watcher);
    let start = Instant::now();
    wait_for(watcher, WORKERS, "0");
    assert!(start.elapsed() < Duration::from_secs(5), "they went on: {:?}", start.elapsed());
}

fn pid(c: &mut Client) -> String {
    c.send("select pg_backend_pid()").trim().to_owned()
}

#[test]
fn a_statement_has_workers_that_see_what_its_transaction_did() {
    let mut c = with_workers();
    let plan =
        c.send("explain (analyze, costs off, timing off, summary off) select count(*) from t");
    assert!(plan.contains("Workers Launched: 2"), "{plan}");
    c.run("set my.own = '990'");
    c.run("begin");
    c.run("create table own (n int) with (parallel_workers = 2)");
    c.run("insert into own select n from t");
    let query = "select count(*), sum(n) from own where n > current_setting('my.own')::int";
    let plan = c.send(&format!("explain (analyze, costs off, timing off, summary off) {query}"));
    assert!(plan.contains("Workers Launched: 2"), "{plan}");
    assert_eq!(c.send(query), "10|9955\n");
    // Its transaction and its statement began at the same time as those of the session.
    let times = "select count(*) from own where now() = (select now()) \
                 and statement_timestamp() = (select statement_timestamp())";
    assert_eq!(c.send(times), "1000\n");
    c.run("rollback");
    assert_eq!(c.send("select count(*) from t"), "1000\n");
    wait_for(&mut c, WORKERS, "0");
    // Those that ended hold back no change of the schema.
    c.run("set statement_timeout = '30s'");
    for n in 0..3 {
        c.run(&format!("create role after{n}"));
        c.run("analyze t");
    }
}

/// A thread that waits for work keeps the lease of the schema it read with, which whoever changes the schema waits for.
#[test]
fn the_schema_changes_at_once_after_a_statement_with_workers() {
    let mut c = with_workers();
    assert_eq!(c.send("select count(*) from t"), "1000\n");
    wait_for(&mut c, WORKERS, "0");
    let start = Instant::now();
    c.run("create table another (n int)");
    c.run("drop table another");
    assert!(start.elapsed() < Duration::from_secs(5), "it took {:?}", start.elapsed());
}

#[test]
fn no_more_workers_start_than_there_may_be() {
    let mut c = with_workers();
    let query = "explain (analyze, costs off, timing off, summary off) select count(*) from t";
    c.run("set max_parallel_workers = 1");
    assert!(c.send(query).contains("Workers Launched: 1"));
    c.run("set max_parallel_workers = 0");
    let plan = c.send(query);
    assert!(plan.contains("Workers Launched: 0"), "{plan}");
    assert_eq!(c.send("select count(*) from t"), "1000\n");
}

#[test]
fn an_error_in_a_worker_is_that_of_the_statement() {
    let mut c = with_workers();
    let failed = c.send("select sum(1 / (n - 500)) from t");
    assert_eq!(failed, "ERROR: division by zero CONTEXT: parallel worker\n");
    // The session goes on, and so do the threads.
    assert_eq!(c.send("select count(*) from t"), "1000\n");
    wait_for(&mut c, WORKERS, "0");
}

#[test]
fn the_notices_of_a_worker_reach_the_client() {
    let mut c = with_workers();
    c.run(
        "create function told(n int) returns int language plpgsql parallel safe as \
         $$ begin if n = 7 then raise notice 'it is %', n; end if; return n; end $$",
    );
    c.put(b"Q", b"select sum(told(n)) from t\0");
    let mut notices = Vec::new();
    loop {
        match c.next() {
            (b'N', body) => notices.push(message(&body)),
            (b'E', body) => panic!("{}", message(&body)),
            (b'Z', _) => break,
            _ => {}
        }
    }
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("it is 7"), "{notices:?}");
    assert!(notices[0].contains("parallel worker"), "{notices:?}");
}

#[test]
fn a_cancellation_stops_the_workers() {
    let mut c = with_workers();
    let mut watcher = c.beside();
    let leader = pid(&mut c);
    c.put(b"Q", format!("{SLOW}\0").as_bytes());
    come_and_go(&mut watcher, &leader, |watcher| {
        assert_eq!(watcher.send(&format!("select pg_cancel_backend({leader})")), "t\n");
    });
    assert_eq!(c.answer(), "ERROR: canceling statement due to user request\n");
    assert_eq!(c.send("select count(*) from t"), "1000\n");
}

#[test]
fn a_worker_that_is_ended_ends_the_statement() {
    let mut c = with_workers();
    let mut watcher = c.beside();
    let leader = pid(&mut c);
    c.put(b"Q", format!("{SLOW}\0").as_bytes());
    come_and_go(&mut watcher, &leader, |watcher| {
        let one = "select pg_terminate_backend(min(pid)) from pg_stat_activity \
                   where backend_type = 'parallel worker'";
        assert_eq!(watcher.send(one), "t\n");
    });
    let failed = c.answer();
    assert!(failed.starts_with("ERROR: "), "{failed}");
    assert_eq!(c.send("select count(*) from t"), "1000\n");
}

#[test]
fn a_connection_that_closes_leaves_no_workers() {
    let mut c = with_workers();
    let mut watcher = c.beside();
    let leader = pid(&mut c);
    // Its rows go as they come, so that it is seen that nobody reads them.
    c.put(b"Q", b"select repeat('x', 10000), pg_sleep(0.02) from t\0");
    come_and_go(&mut watcher, &leader, |_| drop(c));
    let there = format!("select count(*) from pg_stat_activity where pid = {leader}");
    wait_for(&mut watcher, &there, "0");
    share(&mut watcher);
    assert_eq!(watcher.send("select count(*) from t"), "1000\n");
}
