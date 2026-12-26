//! A session that waits for one of another node goes on because that node says that it ended (033 FR-005), and not when it
//! looks again. What is counted are the notices: the time of a wait says nothing in a busy machine. And many sessions of a
//! core that wait at once for longer than a silent transaction lasts all go on (033 FR-004). A change of the schema waits
//! only for the statements in course, and not for what they leave behind (031 FR-003).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use std::net::SocketAddr;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{READY, config, until};
#[cfg(target_os = "linux")]
use rel_client::{Client, first_values, state};
#[cfg(target_os = "linux")]
use teseladb_range::intents::ABANDONED_AFTER_MS;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_server::rel::{Access, RelPortConfig};

/// How many times one waits. One of them may look just when the other ends and before the notice comes, so not all count.
#[cfg(target_os = "linux")]
const ROUNDS: u64 = 20;

/// How long one waits until it looks only from time to time.
#[cfg(target_os = "linux")]
const SETTLED: Duration = Duration::from_millis(200);

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "who_waits_for_a_session_of_another_node_is_told_that_it_ended",
                who_waits_for_a_session_of_another_node_is_told_that_it_ended,
            ),
            (
                "many_transactions_of_a_core_that_wait_at_once_all_go_on",
                many_transactions_of_a_core_that_wait_at_once_all_go_on,
            ),
            (
                "a_statement_that_ended_holds_back_no_change_of_the_schema",
                a_statement_that_ended_holds_back_no_change_of_the_schema,
            ),
        ],
        &[("rel", node), ("one core", one_core)],
    );
}

#[cfg(target_os = "linux")]
fn node(args: &NodeArgs) -> NodeConfig {
    let addrs = vec![SocketAddr::from(([127, 0, 0, 1], 0))];
    let access = Access { insecure: true, ..Access::default() };
    let rel = Some(RelPortConfig { addrs, tls: None, access });
    NodeConfig { rel, ..config(args.join.clone()) }
}

#[cfg(target_os = "linux")]
fn one_core(args: &NodeArgs) -> NodeConfig {
    NodeConfig { cores: Some(1), ..node(args) }
}

#[cfg(target_os = "linux")]
fn done(client: &mut Client, text: &str) {
    let answer = client.query(text);
    assert_eq!(state(&answer), None, "{text}: {answer:?}");
}

#[cfg(target_os = "linux")]
fn who_waits_for_a_session_of_another_node_is_told_that_it_ended() {
    let first = start_self("rel", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let second = start_self("rel", &[first.peer_addr().to_string()], None, &[]);
    assert!(second.wait_ready(READY));
    let client = |node: &NodeProc| Client::new(node.rel_addrs()[0]);
    let (mut reads, mut looks) = (client(&first), client(&first));
    done(&mut looks, "create table t (a int primary key)");
    let mut waits = client(&second);
    let mut told = 0;
    for round in 0..ROUNDS {
        // Only its node knows of the lock of who reads.
        done(&mut reads, "begin; select a from t");
        waits.send("begin; lock table t in access exclusive mode; commit");
        until("the other session to wait", || {
            let waiting = "select count(*) from pg_stat_activity where wait_event_type = 'Lock'";
            (first_values(&looks.query(waiting)) == ["1"]).then_some(())
        });
        // At first it looks again in no time and a notice finds it looking. One that came late in the round before is taken
        // meanwhile.
        std::thread::sleep(SETTLED);
        let seen = second.rel_woken();
        done(&mut reads, "commit");
        let answer = waits.answer();
        assert_eq!(state(&answer), None, "round {round}: {answer:?}");
        told += u64::from(second.rel_woken() > seen);
    }
    assert!(told > ROUNDS / 2, "{told} of {ROUNDS} waits ended with a notice");
    drop((reads, looks, waits));
    // The first one stops without most of the cluster, which no longer answers it.
    for (name, mut node) in [("second", second), ("first", first)] {
        let ended = node.terminate();
        assert!(ended.success(), "the {name} node: {ended}\n{}", node.log_text());
    }
}

/// One that lasts longer than a change leaves its core, as it ends, with a lease of the version before, and the core has
/// nothing newer.
#[cfg(target_os = "linux")]
fn a_statement_that_ended_holds_back_no_change_of_the_schema() {
    /// Enough for each core to have some.
    const SESSIONS: usize = 8;
    const ENDLESS: &str =
        "with recursive r (n) as (select 1 union all select 1 from r) select count(*) from r";
    const RUNNING: &str =
        "select pid from pg_stat_activity where state = 'active' and query like 'with recursive%'";
    /// A lease that nobody gives back lasts a minute, and its core looks at it when half of that is over.
    const LIMIT: Duration = Duration::from_secs(10);
    let node = start_self("rel", &[], None, &[]);
    assert!(node.wait_ready(READY));
    let client = || Client::new(node.rel_addrs()[0]);
    let mut changes = client();
    let mut long: Vec<_> = (0..SESSIONS).map(|_| client()).collect();
    long.iter_mut().for_each(|session| session.send(ENDLESS));
    until("the statements to run", || (changes.values(RUNNING).len() == SESSIONS).then_some(()));
    done(&mut changes, "create table a (a int)");
    let running = changes.values(RUNNING);
    assert_eq!(running.len(), SESSIONS);
    for pid in running {
        done(&mut changes, &format!("select pg_cancel_backend({pid})"));
    }
    for session in &mut long {
        assert_eq!(state(&session.answer()).as_deref(), Some("57014"));
    }
    let began = Instant::now();
    done(&mut changes, "create table b (a int)");
    let took = began.elapsed();
    assert!(took < LIMIT, "it waited for {took:?}");
}

/// Half of them wait for a row and the other half for their client.
#[cfg(target_os = "linux")]
fn many_transactions_of_a_core_that_wait_at_once_all_go_on() {
    const SESSIONS: usize = 256;
    let node = start_self("one core", &[], None, &[]);
    assert!(node.wait_ready(READY));
    let client = || Client::new(node.rel_addrs()[0]);
    let mut holds = client();
    done(&mut holds, "create table t (a int primary key, b int)");
    done(&mut holds, "create table w (a int primary key)");
    done(&mut holds, "insert into t values (1, 0)");
    done(&mut holds, "begin; update t set b = b + 1 where a = 1");
    let mut sessions: Vec<_> = (0..SESSIONS).map(|_| client()).collect();
    for (n, session) in sessions.iter_mut().enumerate() {
        done(session, &format!("begin; insert into w values ({n})"));
    }
    let (wait, idle) = sessions.split_at_mut(SESSIONS / 2);
    for session in wait.iter_mut() {
        session.send("update t set b = b + 1 where a = 1; commit");
    }
    std::thread::sleep(Duration::from_millis(2 * ABANDONED_AFTER_MS));
    // Whoever finds something of a transaction undoes it if it is silent.
    for n in 0..SESSIONS {
        done(&mut holds, &format!("select a from w where a = {n}"));
    }
    done(&mut holds, "commit");
    for (n, session) in wait.iter_mut().enumerate() {
        let answer = session.answer();
        assert_eq!(state(&answer), None, "{n}: {answer:?}");
    }
    idle.iter_mut().for_each(|session| done(session, "commit"));
    let all = [(SESSIONS / 2 + 1).to_string(), SESSIONS.to_string()];
    assert_eq!(first_values(&holds.query("select b from t")), all[..1]);
    assert_eq!(first_values(&holds.query("select count(*) from w")), all[1..]);
}

#[cfg(not(target_os = "linux"))]
fn main() {}
