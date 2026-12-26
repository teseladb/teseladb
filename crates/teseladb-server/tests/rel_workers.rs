//! The statements whose work several sessions share, in a node and between nodes (035 FR-010): an error in a worker, a
//! cancellation, a client that leaves and a node that is lost end them all.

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
    workers::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod workers {
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use teseladb_keys::rel::{ROWS, TableSpace};
    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};
    use teseladb_sqlwire::messages::Backend;

    use crate::common::{READY, config, until};
    use crate::procs;
    use crate::rel_client::{Client, first_values, state};

    const WORKERS: &str = "from pg_stat_activity where backend_type = 'parallel worker'";
    /// It takes more than ten seconds between three workers.
    const SLOW: &str = "select count(*) from t where pg_sleep(0.05)::text = ''";
    /// The most that the sessions of a statement that ended may take to go: less than half of what the statement takes.
    const SOON: Duration = Duration::from_secs(8);
    /// The same for those of a node that died, which is there for the others until ten seconds after it last said so.
    const ONCE_GONE: Duration = Duration::from_secs(12);

    pub fn main() {
        procs::main(
            &[
                ("the_workers_of_a_node_do_the_work_of_a_statement", in_a_node),
                ("the_workers_of_other_nodes_do_the_work_of_a_statement", between_nodes),
                ("each_worker_reads_in_its_node_and_every_row_once_as_the_leaders_change", near),
            ],
            &[("rel", recipe), ("small", small)],
        );
    }

    fn recipe(args: &NodeArgs) -> NodeConfig {
        let addrs = vec![SocketAddr::from(([127, 0, 0, 1], 0))];
        let access = Access { insecure: true, ..Access::default() };
        let rel = Some(RelPortConfig { addrs, tls: None, access });
        NodeConfig { rel, ..config(args.join.clone()) }
    }

    /// One whose ranges are cut soon.
    fn small(args: &NodeArgs) -> NodeConfig {
        let admin_listen = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
        NodeConfig { split_bytes: 256 << 10, admin_listen, ..recipe(args) }
    }

    fn start(join: &[String]) -> NodeProc {
        start_as("rel", join)
    }

    fn start_as(recipe: &str, join: &[String]) -> NodeProc {
        let node = start_self(recipe, join, None, &[]);
        assert!(node.wait_ready(READY));
        node
    }

    fn done(c: &mut Client, text: &str) {
        let answer = c.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }

    fn one(c: &mut Client, text: &str) -> String {
        let answer = c.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
        first_values(&answer).concat()
    }

    /// A client whose statements have three workers and leave them all the work, up to a number of them in a node.
    fn client(node: &NodeProc, in_a_node: usize) -> Client {
        let mut c = Client::new(node.rel_addrs()[0]);
        for set in ["parallel_setup_cost = 0", "parallel_tuple_cost = 0"] {
            done(&mut c, &format!("set {set}"));
        }
        done(&mut c, "set parallel_leader_participation = off");
        done(&mut c, "set max_parallel_workers_per_gather = 3");
        done(&mut c, &format!("set max_parallel_workers = {in_a_node}"));
        c
    }

    fn fill(c: &mut Client) {
        done(c, "create table t (n int) with (parallel_workers = 3)");
        done(c, "insert into t select generate_series(1, 1000)");
    }

    /// The workers of the statement that a client sent are there, something ends it, and they are not.
    fn come_and_go(looks: &mut Client, leader: i32, end: impl FnOnce(&mut Client)) {
        come_and_go_in(SOON, looks, leader, end);
    }

    fn come_and_go_in(
        limit: Duration,
        looks: &mut Client,
        leader: i32,
        end: impl FnOnce(&mut Client),
    ) {
        until("the workers", || {
            let count = one(looks, &format!("select count(*) {WORKERS} and leader_pid = {leader}"));
            (count == "3").then_some(())
        });
        end(looks);
        let ended = Instant::now();
        gone(looks);
        assert!(ended.elapsed() < limit, "they went on: {:?}", ended.elapsed());
    }

    fn gone(looks: &mut Client) {
        until("the workers to end", || {
            (one(looks, &format!("select count(*) {WORKERS}")) == "0").then_some(())
        });
    }

    /// Everything that ends a statement whose workers may be anywhere.
    fn all_of_it(node: &NodeProc, in_a_node: usize) {
        let new = || client(node, in_a_node);
        let (mut c, mut looks) = (new(), new());
        let analyze = "explain (analyze, costs off, timing off, summary off)";
        let plan = first_values(&c.query(&format!("{analyze} select count(*) from t"))).join("\n");
        assert!(plan.contains("Workers Launched: 3"), "{plan}");
        assert_eq!(one(&mut c, "select sum(n) from t"), "500500");

        // What its transaction did and did not commit is there for them.
        done(&mut c, "begin");
        done(&mut c, "create table own (n int) with (parallel_workers = 3)");
        done(&mut c, "insert into own select n from t where n > 990");
        assert_eq!(one(&mut c, "select sum(n) from own"), "9955");
        done(&mut c, "rollback");

        // Rows that go from some workers to others.
        done(&mut c, "set enable_mergejoin = off");
        done(&mut c, "set enable_nestloop = off");
        assert_eq!(one(&mut c, "select count(*) from t a join t b using (n)"), "1000");

        let failed = c.query("select sum(1 / (n - 500)) from t");
        assert_eq!(state(&failed).as_deref(), Some("22012"), "{failed:?}");
        let context = |m: &Backend| match m {
            Backend::ErrorResponse(all) => {
                all.iter().find(|(k, _)| *k == b'W').map(|(_, v)| v.clone())
            }
            _ => None,
        };
        assert_eq!(failed.iter().find_map(context).as_deref(), Some("parallel worker"));
        gone(&mut looks);

        let leader = c.key.0;
        c.send(SLOW);
        come_and_go(&mut looks, leader, |looks| {
            assert_eq!(one(looks, &format!("select pg_cancel_backend({leader})")), "t");
        });
        assert_eq!(state(&c.answer()).as_deref(), Some("57014"));
        assert_eq!(one(&mut c, "select count(*) from t"), "1000");

        c.send(SLOW);
        come_and_go(&mut looks, leader, |looks| {
            let end = format!("select pg_terminate_backend(min(pid)) {WORKERS}");
            assert_eq!(one(looks, &end), "t");
        });
        assert!(state(&c.answer()).is_some());
        assert_eq!(one(&mut c, "select count(*) from t"), "1000");

        // Nobody reads its rows.
        c.send("select repeat('x', 10000), pg_sleep(0.05) from t");
        come_and_go(&mut looks, leader, |_| drop(c));
        let there = format!("select count(*) from pg_stat_activity where pid = {leader}");
        until("the session to end", || (one(&mut looks, &there) == "0").then_some(()));
        assert_eq!(one(&mut looks, "select count(*) from t"), "1000");
    }

    fn in_a_node() {
        let node = start(&[]);
        fill(&mut client(&node, 8));
        all_of_it(&node, 8);
        node.stop();
    }

    fn between_nodes() {
        let first = start(&[]);
        let join = [first.peer_addr().to_string()];
        let (second, mut third) = (start(&join), start(&join));
        fill(&mut client(&first, 1));
        // Each node has one.
        all_of_it(&first, 1);

        let mut c = client(&first, 1);
        let mut looks = client(&first, 1);
        c.send(SLOW);
        come_and_go_in(ONCE_GONE, &mut looks, c.key.0, |_| third.kill());
        let answer = c.answer();
        assert!(state(&answer).is_some(), "{answer:?}");
        assert_eq!(one(&mut looks, "select count(*) from t"), "1000");
        second.stop();
        first.stop();
    }

    /// The rows of `wide`, of some 3 MiB: more than ten ranges.
    const WIDE: i32 = 8_000;

    fn metric(nodes: &[NodeProc], name: &str) -> u64 {
        let of = |node: &NodeProc| -> u64 {
            let at = node.admin_addr().expect("an administration port").to_string();
            let (_, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
            let text = String::from_utf8(body).unwrap();
            let found = |line: &str| line.strip_prefix(name)?.strip_prefix(' ')?.parse().ok();
            text.lines().find_map(found).unwrap_or_else(|| panic!("{name} in {text}"))
        };
        nodes.iter().map(of).sum::<u64>()
    }

    /// Who leads each range of the rows of a table, as a node knows it.
    fn leaders(node: &NodeProc, space: TableSpace) -> Vec<u64> {
        let (start, end) = space.part_span(ROWS);
        let inside = |from: &[u8], to: &[u8]| from < &*end && (to.is_empty() || to > &*start);
        let ranges = node.ranges();
        let of = ranges.iter().filter(|r| inside(&r.start, &r.end));
        of.map(|r| r.leader_hint.map_or(0, |n| n.0)).collect()
    }

    fn near() {
        let first = start_as("small", &[]);
        let join = [first.peer_addr().to_string()];
        let nodes = [first, start_as("small", &join), start_as("small", &join)];
        let mut c = client(&nodes[0], 8);
        done(&mut c, "create table wide (n int, pad text) with (parallel_workers = 3)");
        let pad = (0..10).map(|i| format!("md5((g + {i})::text)")).collect::<Vec<_>>().join("||");
        for from in (0..WIDE).step_by(1_000) {
            let rows = format!("generate_series({}, {}) g", from + 1, from + 1_000);
            done(&mut c, &format!("insert into wide select g, {pad} from {rows}"));
        }
        let number = |c: &mut Client, text: &str| one(c, text).parse::<u32>().unwrap();
        let space = TableSpace {
            database: number(
                &mut c,
                "select oid from pg_database where datname = current_database()",
            ),
            table: number(&mut c, "select pg_relation_filenode('wide')"),
        };
        until("rows that every node leads", || {
            let mut leaders = leaders(&nodes[0], space);
            leaders.sort_unstable();
            leaders.dedup();
            (leaders.len() == 3 && leaders[0] != 0).then_some(())
        });

        let whole = "select concat_ws(' ', count(*), count(distinct n), sum(n)) from wide";
        let all = format!("{WIDE} {WIDE} {}", i64::from(WIDE) * i64::from(WIDE + 1) / 2);
        let scans = "teseladb_pushed_row_scans_for_other_nodes_total";
        // A leader that moves in the middle is read from further away: another try finds them still.
        let sum = "select sum(n) from wide";
        let total = one(&mut c, sum);
        until("workers that read only in their nodes", || {
            let before = metric(&nodes, scans);
            assert_eq!(one(&mut c, sum), total);
            (metric(&nodes, scans) == before).then_some(())
        });
        assert_eq!(one(&mut c, whole), all);
        // This session alone reads from the others.
        done(&mut c, "set max_parallel_workers_per_gather = 0");
        let before = metric(&nodes, scans);
        assert_eq!(one(&mut c, sum), total);
        assert!(metric(&nodes, scans) > before);
        done(&mut c, "set max_parallel_workers_per_gather = 3");

        // A node gives up what it leads while the workers read, the one it has too.
        let slow =
            "select concat_ws(' ', count(*), sum(n)) from wide where pg_sleep(0.003)::text = ''";
        let right = format!("{WIDE} {total}");
        let at = nodes[0].admin_addr().unwrap().to_string();
        let drain = format!("/admin/nodes/{}/drain", nodes[2].node_id().0);
        let (status, body) = request(&at, Method::Post, &drain, b"").unwrap();
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        until("a statement in whose middle the leaders changed", || {
            let before = leaders(&nodes[0], space);
            let answer = c.query(slow);
            match state(&answer) {
                None => assert_eq!(first_values(&answer).concat(), right),
                failed => assert_eq!(failed.as_deref(), Some("40001"), "{answer:?}"),
            }
            (leaders(&nodes[0], space) != before).then_some(())
        });
        assert_eq!(one(&mut c, whole), all);
        assert!(nodes.into_iter().map(NodeProc::stop).all(|status| status.success()));
    }
}
