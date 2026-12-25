//! Stopping the node the others joined through (005 US3, SC-004; 007 FR-010): once its ranges
//! have a voter on each node, the two that stay elect new leaders for Group 0 and for the ranges
//! and answer reads and writes within the failover budget, without the seed they joined through.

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
    use std::time::{Duration, Instant};

    use teseladb_server::procs::{NodeProc, start_self};
    use teseladb_types::NodeId;

    use crate::common::{READY, config};
    use crate::procs;
    use crate::rel_client::Client;

    pub fn main() {
        procs::main(
            &[(
                "the_two_nodes_left_answer_reads_and_writes_soon_after_the_seed_stops",
                the_two_nodes_left_answer_reads_and_writes_soon_after_the_seed_stops,
            )],
            &[("node", |a| config(a.join.clone()))],
        );
    }

    /// What a node may take to say how one of its ranges is.
    const ANSWER: Duration = Duration::from_secs(5);
    /// The time the two nodes left may take to answer reads and writes again: a leader replaced in
    /// under a second (005 SC-004) plus the retry within server selection, 2 s (005 FR-019).
    const FAILOVER: Duration = Duration::from_secs(3);

    /// A node process, ready.
    fn start(join: Vec<String>) -> NodeProc {
        let node = start_self("node", &join, None, &[]);
        assert!(node.wait_ready(READY));
        node
    }

    /// Runs a statement until it goes well, or panics with its last error once [`FAILOVER`] has passed since `since`.
    fn answered_within(since: Instant, c: &mut Client, text: &str) {
        loop {
            let r = c.attempt(text);
            assert!(since.elapsed() < FAILOVER, "{text}: {r:?} after {:?}", since.elapsed());
            if r.is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether Group 0 and each range `node` routes have a voter on each of the three nodes, waiting
    /// at most [`READY`].
    fn replicated(node: &NodeProc) -> bool {
        let end = Instant::now() + READY;
        let three = |v: &[NodeId]| v.len() == 3;
        while Instant::now() < end {
            let group0 = node.view(ANSWER).is_some_and(|v| three(&v.voters));
            let ranges = node.ranges().iter().all(|e| {
                node.range_status(e.group, ANSWER)
                    .is_some_and(|s| three(&s.voters) && s.learners.is_empty())
            });
            if group0 && ranges {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn the_two_nodes_left_answer_reads_and_writes_soon_after_the_seed_stops() {
        let first = start(Vec::new());
        let seed = vec![first.peer_addr().to_string()];
        let others: Vec<NodeProc> = (0..2).map(|_| start(seed.clone())).collect();
        let mut clients: Vec<Client> = others.iter().map(Client::of).collect();
        Client::of(&first).run("create table c (id int primary key)");
        clients[0].run("insert into c values (1)");
        assert_eq!(clients[1].one("select count(*) from c"), "1");

        // Every range and Group 0 reach a voter on each node (the balancer looks as soon as a node
        // joins or starts, and again as each change settles).
        assert!(replicated(&first), "{:?}", first.ranges());
        let stopped = Instant::now();
        assert!(first.stop().success());
        for (i, c) in clients.iter_mut().enumerate() {
            // One whose answer is lost may have gone in.
            let write = format!("insert into c values ({}) on conflict do nothing", 10 + i);
            answered_within(stopped, c, &write);
            answered_within(stopped, c, "select id from c where id = 1");
        }
        assert_eq!(clients[1].rows("select id from c order by id"), [["1"], ["10"], ["11"]]);
        drop(clients);
        assert!(others.into_iter().map(NodeProc::stop).all(|s| s.success()));
    }
}
