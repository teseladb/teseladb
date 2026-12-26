//! What the ranges are asked for by a statement that is prepared, with one node (036 FR-002). It is work counted, not time:
//! the tests of the session say which requests they are, and this one that a node adds none of its own.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config};
    use crate::procs;
    use crate::rel_client::{Client, state};

    /// Executions after which the plan of a prepared statement is kept, and those of each count.
    const WARM: u32 = 8;
    const RUNS: u32 = 100;
    /// The counts of which the lowest is taken: a node renews what it holds and works out statistics from time to time.
    const COUNTS: u32 = 5;
    /// What a node may ask for on its own while a hundred statements run.
    const OWN: u64 = 20;

    /// How many quiet seconds in a row say that a new cluster has the statistics of its catalogs, and how long that may take.
    const CALM: u32 = 5;
    const SETTLES: Duration = Duration::from_secs(180);
    /// What each node may ask for in one of those seconds: it says that it is there and renews what it holds.
    const CALM_ASKS: u64 = 20;

    /// A statement, its values and how many requests it needs, whatever the node.
    type Case = (&'static str, fn(u32) -> Vec<String>, u64);

    fn id(n: u32) -> Vec<String> {
        vec![(n % 900 + 1).to_string()]
    }

    const CASES: [Case; 6] = [
        ("select balance from accounts where id = $1", id, 1),
        (
            "select sum(balance) from accounts where id between $1::bigint and $1::bigint + 99",
            id,
            1,
        ),
        ("update accounts set balance = balance + 1 where id = $1", id, 1),
        // One more than the other table: the sequence of its key gives a number.
        ("insert into history (account) values ($1)", id, 2),
        ("insert into accounts values ($1, 0, 'new')", |n| vec![(n + 5000).to_string()], 1),
        ("delete from accounts where id = $1", |n| vec![(n + 5000).to_string()], 1),
    ];

    pub fn main() {
        procs::main(
            &[("a_statement_by_key_asks_one_node_for_what_it_needs", || check(1))],
            &[("rel", node)],
        );
    }

    fn node(args: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        let rel = Some(RelPortConfig { addrs: vec![local], tls: None, access });
        NodeConfig { rel, admin_listen: Some(local), ..config(args.join.clone()) }
    }

    /// What the cores of the nodes were asked for since they started.
    fn asked(nodes: &[NodeProc]) -> u64 {
        const COUNT: &str = "teseladb_stage_seconds_count{stage=\"core_request\"} ";
        let of = |node: &NodeProc| {
            let at = node.admin_addr().unwrap().to_string();
            let (status, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
            assert_eq!(status, 200);
            let text = String::from_utf8(body).unwrap();
            let count =
                text.lines().find_map(|l| l.strip_prefix(COUNT)?.trim().parse::<u64>().ok());
            count.expect("the count of the requests")
        };
        nodes.iter().map(of).sum()
    }

    /// Waits until the nodes do only what they do from time to time. A new cluster works out the statistics of its catalogs,
    /// and those requests are of no statement of this test.
    fn settle(nodes: &[NodeProc]) {
        let until = Instant::now() + SETTLES;
        let (mut calm, mut seen) = (0, Vec::new());
        while calm < CALM {
            assert!(Instant::now() < until, "the cluster never was quiet: {seen:?}");
            let before = asked(nodes);
            std::thread::sleep(Duration::from_secs(1));
            seen.push(asked(nodes) - before);
            let is_calm = seen.last() <= Some(&(CALM_ASKS * nodes.len() as u64));
            calm = if is_calm { calm + 1 } else { 0 };
        }
        println!("{} nodes, requests in each second until it was quiet: {seen:?}", nodes.len());
    }

    fn done(client: &mut Client, text: &str) {
        let answer = client.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }

    fn check(count: usize) {
        let first = start_self("rel", &[], None, &[]);
        assert!(first.wait_ready(READY));
        let join = [first.peer_addr().to_string()];
        let mut nodes = vec![first];
        for _ in 1..count {
            let node = start_self("rel", &join, None, &[]);
            assert!(node.wait_ready(READY));
            nodes.push(node);
        }
        let mut maker = Client::new(nodes[0].rel_addrs()[0]);
        for text in [
            "create table accounts (id bigint primary key, balance bigint not null, filler text not null)",
            "insert into accounts select g, 0, repeat('x', 80) from generate_series(1, 1000) g",
            "create table history (id bigint generated always as identity primary key, account bigint)",
            "analyze accounts",
        ] {
            done(&mut maker, text);
        }
        settle(&nodes);
        let mut wrong = Vec::new();
        for node in &nodes {
            let mut c = Client::new(node.rel_addrs()[0]);
            for (n, (text, values, most)) in CASES.into_iter().enumerate() {
                let name = format!("s{n}");
                assert_eq!(state(&c.prepare(&name, text)), None, "{text}");
                let mut at = 0;
                let mut run = |c: &mut Client, times: u32| {
                    for _ in 0..times {
                        let answer = c.execute(&name, &values(at));
                        assert_eq!(state(&answer), None, "{text}: {answer:?}");
                        at += 1;
                    }
                };
                run(&mut c, WARM);
                let mut least = u64::MAX;
                for _ in 0..COUNTS {
                    let before = asked(&nodes);
                    run(&mut c, RUNS);
                    least = least.min(asked(&nodes) - before);
                }
                println!("{count} nodes, {least} requests in {RUNS}: {text}");
                // The node that sends a request to another counts it, and so does the one that answers it.
                let times = if count == 1 { 1 } else { 2 };
                if least > most * u64::from(RUNS) * times + OWN * count as u64 {
                    wrong.push(format!("{least} requests in {RUNS}: {text}"));
                }
            }
            done(&mut c, "delete from accounts where id > 5000");
        }
        assert!(wrong.is_empty(), "{count} nodes: {wrong:#?}");
        drop(maker);
        for mut node in nodes.into_iter().rev() {
            let ended = node.terminate();
            assert!(ended.success(), "{ended}\n{}", node.log_text());
        }
    }
}
