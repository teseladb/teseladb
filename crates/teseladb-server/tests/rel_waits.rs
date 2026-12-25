//! A session that waits for one of another node goes on because that node says that it ended (033 FR-005), and not when it
//! looks again. What is counted are the notices: the time of a wait says nothing in a busy machine.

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
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{READY, config, until};
#[cfg(target_os = "linux")]
use rel_client::{Client, first_values, state};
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
        &[(
            "who_waits_for_a_session_of_another_node_is_told_that_it_ended",
            who_waits_for_a_session_of_another_node_is_told_that_it_ended,
        )],
        &[("rel", node)],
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

#[cfg(not(target_os = "linux"))]
fn main() {}
