//! Three node processes, the client on a node that does not lead the ranges of its table (010 FR-027, FR-034). A filter, a
//! grouping, an index and a write of many rows give there what they give on the node that leads them, whatever the plan and
//! wherever each part of the work runs.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/ranges.rs"]
mod ranges;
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

    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeProc, start_self};
    use teseladb_types::{GroupId, NodeId};

    use crate::common::{self, READY, local, until};
    use crate::procs;
    use crate::ranges;
    use crate::rel_client::Client;

    pub fn main() {
        procs::main(
            &[
                (
                    "a_grouping_gives_the_same_on_a_node_that_leads_nothing",
                    a_grouping_gives_the_same_on_a_node_that_leads_nothing,
                ),
                (
                    "a_filter_and_an_index_give_the_same_on_a_node_that_leads_nothing",
                    a_filter_and_an_index_give_the_same_on_a_node_that_leads_nothing,
                ),
                (
                    "a_write_of_many_rows_reaches_the_leaders_of_other_nodes",
                    a_write_of_many_rows_reaches_the_leaders_of_other_nodes,
                ),
            ],
            &[("node", |a| config(a.join.clone()))],
        );
    }

    const ROWS: usize = 7_000;
    /// The table goes in five ranges, the last one much longer than the rest.
    const CUTS: [&str; 4] = ["(400)", "(1100)", "(1700)", "(2300)"];
    /// The settings of each plan of a scan.
    const PLANS: [[&str; 2]; 3] = [["on", "on"], ["off", "on"], ["off", "off"]];

    fn config(join: Vec<String>) -> NodeConfig {
        NodeConfig { admin_listen: Some(local()), ..common::config(join) }
    }

    /// Three node processes of [`config`], with the table `c` in the first one.
    fn cluster() -> Vec<NodeProc> {
        let first = start_self("node", &[], None, &[]);
        assert!(first.wait_ready(READY));
        let seed = vec![first.peer_addr().to_string()];
        let mut nodes = vec![first];
        for _ in 0..2 {
            let node = start_self("node", &seed, None, &[]);
            assert!(node.wait_ready(READY));
            nodes.push(node);
        }
        let mut c = Client::of(&nodes[0]);
        c.run("create table c (id int primary key, v int, x numeric, f float8, k int, t text collate \"C\")");
        let last = ROWS - 1;
        c.run(&format!(
            "insert into c select i, i * 10, i / 4.0, i / 8.0, i % 7, 't' || i % 7 from generate_series(0, {last}) i"
        ));
        c.run("create index c_k on c (k)");
        ranges::cut(&nodes[0].admin_addr().unwrap().to_string(), "c", &CUTS);
        nodes
    }

    /// The node that leads each range of the table, once those with a replica agree.
    fn leaders(nodes: &[NodeProc]) -> Option<Vec<NodeId>> {
        let at = nodes[0].admin_addr()?.to_string();
        let of = |id: &u64| {
            let said: Vec<NodeId> = nodes
                .iter()
                .filter_map(|n| n.range_status(GroupId(*id), Duration::from_secs(2)))
                .filter(|s| s.role.is_some())
                .map(|s| s.leader)
                .collect();
            let first = *said.first()?;
            (first.0 != 0 && said.iter().all(|l| *l == first)).then_some(first)
        };
        ranges::of_table(&at, "c").ok()?.iter().map(of).collect()
    }

    /// A node that leads some range of the table less than the rest do, with whom leads them.
    fn away(nodes: &[NodeProc]) -> (&NodeProc, Vec<NodeId>) {
        let leaders = until("a leader of every range", || leaders(nodes));
        let led = |n: &&NodeProc| leaders.iter().filter(|l| **l == n.node_id()).count();
        let node = nodes.iter().min_by_key(led).unwrap();
        assert!(led(&node) < leaders.len(), "{leaders:?}");
        (node, leaders)
    }

    /// Checks that `text` gives `wanted` on every node with every plan.
    fn everywhere(nodes: &[NodeProc], text: &str, wanted: &[Vec<String>]) {
        for node in nodes {
            let mut c = Client::of(node);
            for [index, bitmap] in PLANS {
                c.run(&format!("set enable_indexscan = {index}"));
                c.run(&format!("set enable_bitmapscan = {bitmap}"));
                assert_eq!(
                    c.rows(text),
                    wanted,
                    "{text} on {:?}, {index} {bitmap}",
                    node.node_id()
                );
            }
        }
    }

    fn row(values: &[usize]) -> Vec<String> {
        values.iter().map(ToString::to_string).collect()
    }

    fn a_grouping_gives_the_same_on_a_node_that_leads_nothing() {
        let nodes = cluster();
        away(&nodes);
        let of = |k: usize, from: usize| (from..ROWS).filter(move |i| i % 7 == k);
        let group = |k: usize, from: usize| {
            let all = || of(k, from).map(|i| i * 10);
            row(&[k, all().sum(), all().min().unwrap(), all().max().unwrap(), all().count()])
        };
        let groups: Vec<Vec<String>> = (0..7).map(|k| group(k, 0)).collect();
        everywhere(
            &nodes,
            "select k, sum(v), min(v), max(v), count(*) from c group by k order by k",
            &groups,
        );
        // Over some of the ranges, with an order and a limit after.
        let mut some: Vec<(usize, usize)> =
            (0..7).map(|k| (of(k, 900).map(|i| i * 10).sum(), k)).collect();
        some.sort_unstable_by(|a, b| b.cmp(a));
        let some: Vec<Vec<String>> = some.iter().take(3).map(|(s, k)| row(&[*k, *s])).collect();
        everywhere(
            &nodes,
            "select k, sum(v) from c where v >= 9000 group by k order by 2 desc, 1 desc limit 3",
            &some,
        );
        // Without groups, and with fractions, whose sums keep their digits.
        let total: usize = (900..ROWS).map(|i| i * 10).sum();
        everywhere(
            &nodes,
            "select sum(v), count(*) from c where v >= 9000",
            &[row(&[total, ROWS - 900])],
        );
        let sum: usize = (0..ROWS).sum();
        let fractions = format!(
            "select sum(x) * 4 = {sum}, sum(f) * 8 = {sum}, avg(f) * 8 = {sum}::float8 / {ROWS} from c"
        );
        everywhere(&nodes, &fractions, &[vec!["t".into(); 3]]);
        assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
    }

    fn a_filter_and_an_index_give_the_same_on_a_node_that_leads_nothing() {
        let nodes = cluster();
        away(&nodes);
        let ids = |keep: &dyn Fn(usize) -> bool| -> Vec<Vec<String>> {
            (0..ROWS).filter(|i| keep(*i)).map(|i| row(&[i])).collect()
        };
        let by_k = ids(&|i| i % 7 == 3);
        everywhere(&nodes, "select id from c where k = 3 order by id", &by_k);
        everywhere(&nodes, "select id from c where t = 't3' order by id", &by_k);
        everywhere(
            &nodes,
            "select id from c where k = 3 and v >= 9000 order by id",
            &ids(&|i| i % 7 == 3 && i >= 900),
        );
        // A filter that calls a function of the session, and one that reads another table.
        let of_session = "select id from c where k = 3 and v >= length(current_user) order by id";
        everywhere(&nodes, of_session, &ids(&|i| i % 7 == 3 && i >= 1));
        everywhere(
            &nodes,
            "select id from c o where k = 3 and exists (select from c i where i.id = o.id + 6000) order by id",
            &ids(&|i| i % 7 == 3 && i + 6_000 < ROWS),
        );
        assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
    }

    fn a_write_of_many_rows_reaches_the_leaders_of_other_nodes() {
        let nodes = cluster();
        let (client, _) = away(&nodes);
        let mut c = Client::of(client);
        let changed = |rows: Vec<Vec<String>>| rows[0][0].clone();
        let want = (0..ROWS).filter(|i| i % 7 == 3).count().to_string();
        let update =
            "with u as (update c set k = 70 where k = 3 returning id) select count(*) from u";
        assert_eq!(changed(c.rows(update)), want);
        everywhere(&nodes, "select count(*) from c where k = 70", &[vec![want.clone()]]);
        everywhere(&nodes, "select count(*) from c where k = 3", &[vec!["0".into()]]);
        let delete = "with d as (delete from c where k = 70 returning id) select count(*) from d";
        assert_eq!(changed(c.rows(delete)), want);
        let left = (ROWS - want.parse::<usize>().unwrap()).to_string();
        everywhere(&nodes, "select count(*) from c", &[vec![left]]);
        drop(c);
        assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
    }
}
