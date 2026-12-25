//! How many reads the ranges are asked for by a statement (032 FR-008), in one node and in three: the rows an index finds go
//! in a request for each range, and not in one for each row.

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
    reads::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod reads {
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config};
    use crate::procs;
    use crate::rel_client::{Client, first_values, state};

    /// The rows the statement finds, and the most reads it may take.
    const ROWS: u64 = 200;
    const FEW: u64 = 12;

    pub fn main() {
        procs::main(
            &[("in_one_node", in_one_node), ("in_three_nodes", in_three_nodes)],
            &[("rel", recipe)],
        );
    }

    fn recipe(args: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        let rel = Some(RelPortConfig { addrs: vec![local], tls: None, access });
        NodeConfig { rel, admin_listen: Some(local), ..config(args.join.clone()) }
    }

    fn start(join: &[String]) -> NodeProc {
        let node = start_self("rel", join, None, &[]);
        assert!(node.wait_ready(READY));
        node
    }

    fn one(c: &mut Client, text: &str) -> String {
        let answer = c.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
        first_values(&answer).concat()
    }

    /// The reads the ranges of each node were asked for by the sessions.
    fn reads(nodes: &[NodeProc]) -> Vec<u64> {
        let of = |node: &NodeProc| -> u64 {
            let at = node.admin_addr().expect("an administration port").to_string();
            let (_, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
            let text = String::from_utf8(body).unwrap();
            let name = "teseladb_core_reads_total{kind=\"txn\"} ";
            let found = |line: &str| line.strip_prefix(name)?.parse().ok();
            text.lines().find_map(found).unwrap_or_else(|| panic!("{name} in {text}"))
        };
        nodes.iter().map(of).collect()
    }

    fn few_reads(nodes: &[NodeProc]) {
        let mut c = Client::new(nodes[0].rel_addrs()[0]);
        one(&mut c, "create table t (a int primary key, b int, c int)");
        one(&mut c, "create index on t (b)");
        one(&mut c, "insert into t select g, g % 10, g from generate_series(1, 2000) g");
        one(&mut c, "set enable_seqscan = off");
        one(&mut c, "set enable_indexscan = off");
        one(&mut c, "prepare p as select count(c) from t where b = 3");
        // The nodes read for themselves too, so a run with nothing else in it is waited for.
        let (end, mut runs) = (Instant::now() + READY, Vec::new());
        loop {
            let before = reads(nodes);
            assert_eq!(one(&mut c, "execute p"), ROWS.to_string());
            let run: Vec<_> = reads(nodes).iter().zip(before).map(|(now, b)| now - b).collect();
            if run.iter().sum::<u64>() <= FEW {
                return;
            }
            runs.push(run);
            assert!(Instant::now() < end, "the reads of each node in each run: {runs:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn in_one_node() {
        let nodes = [start(&[])];
        few_reads(&nodes);
        assert!(nodes.into_iter().map(NodeProc::stop).all(|status| status.success()));
    }

    fn in_three_nodes() {
        let first = start(&[]);
        let join = [first.peer_addr().to_string()];
        let nodes = [first, start(&join), start(&join)];
        few_reads(&nodes);
        assert!(nodes.into_iter().map(NodeProc::stop).all(|status| status.success()));
    }
}
