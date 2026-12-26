//! What a transaction over two ranges of one node costs to commit (033 FR-022). It is work counted, not time: an entry in
//! each range and one record of the device log, and nothing in the range of the records of the transactions.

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

    /// The rows of the table, which the cut leaves half in each range, and the transactions that are counted.
    const ROWS: u32 = 1000;
    const RUNS: u64 = 100;
    /// The counts of which the lowest is taken: a node writes on its own from time to time.
    const COUNTS: u32 = 5;
    /// What a node may propose and write to its log on its own while those transactions run.
    const OWN: u64 = 20;
    /// How long the cut of the table may take.
    const CUTS: Duration = Duration::from_secs(60);

    /// The writes the ranges proposed, the records of the device log and the times it was told to reach the disk, as
    /// `/metrics` starts their lines.
    const PROPOSALS: &str = "teseladb_stage_seconds_count{stage=\"write_range\"";
    const RECORDS: &str = "teseladb_raftlog_records_total";
    const SYNCS: &str = "teseladb_raftlog_syncs_total";
    /// The ranges of the table, and what cuts it at a key.
    /// The table of the test, in the database every node has.
    fn table() -> String {
        format!("{}.public.accounts", teseladb_names::SQL_WIRE_DEFAULT_DATABASE)
    }

    /// The path of the administration that lists the ranges of the table.
    fn ranges_path() -> String {
        format!("/admin/ranges?table={}", table())
    }

    /// The path of the administration that cuts the table at a key.
    fn cut_path() -> String {
        format!("/admin/ranges/split?table={}", table())
    }

    pub fn main() {
        procs::main(
            &[(
                "a_transaction_over_two_ranges_commits_with_an_entry_in_each_and_one_record",
                check,
            )],
            &[("rel", node)],
        );
    }

    fn node(args: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        let rel = Some(RelPortConfig { addrs: vec![local], tls: None, access });
        NodeConfig { rel, admin_listen: Some(local), ..config(args.join.clone()) }
    }

    fn asked(node: &NodeProc, method: Method, path: &str, body: &str) -> String {
        let at = node.admin_addr().unwrap().to_string();
        let (status, answer) = request(&at, method, path, body.as_bytes()).unwrap();
        let answer = String::from_utf8(answer).unwrap();
        assert_eq!(status, 200, "{path}: {answer}");
        answer
    }

    /// The sum of the series of a counter whose lines start so, whatever their other labels.
    fn counted(node: &NodeProc, start: &str) -> u64 {
        let text = asked(node, Method::Get, "/metrics", "");
        let series = text.lines().filter(|line| line.starts_with(start));
        series.filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok()).sum()
    }

    /// How many ranges hold the table.
    fn ranges(node: &NodeProc) -> usize {
        let listed = teseladb_json::parse(asked(node, Method::Get, &ranges_path(), "").as_bytes());
        let listed = listed.expect("the ranges of the table");
        listed.get("ranges").and_then(|ranges| ranges.as_array()).map_or(0, <[_]>::len)
    }

    fn done(client: &mut Client, text: &str) {
        let answer = client.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }

    fn check() {
        let mut node = start_self("rel", &[], None, &[]);
        assert!(node.wait_ready(READY));
        let mut client = Client::new(node.rel_addrs()[0]);
        done(&mut client, "create table accounts (id bigint primary key, balance bigint not null)");
        let rows = format!("insert into accounts select g, 0 from generate_series(1, {ROWS}) g");
        done(&mut client, &rows);
        let whole = ranges(&node);
        asked(&node, Method::Post, &cut_path(), &format!("({})", ROWS / 2));
        let until = Instant::now() + CUTS;
        while ranges(&node) <= whole {
            assert!(Instant::now() < until, "the table was never cut");
            std::thread::sleep(Duration::from_millis(200));
        }
        let both = format!(
            "begin; update accounts set balance = balance + 1 where id = 1; \
             update accounts set balance = balance + 1 where id = {ROWS}; commit"
        );
        (0..RUNS).for_each(|_| done(&mut client, &both));
        let count = |node: &NodeProc| [PROPOSALS, RECORDS, SYNCS].map(|name| counted(node, name));
        let mut least = [u64::MAX; 3];
        for _ in 0..COUNTS {
            let before = count(&node);
            (0..RUNS).for_each(|_| done(&mut client, &both));
            let after = count(&node);
            least = std::array::from_fn(|n| least[n].min(after[n] - before[n]));
        }
        let [proposals, records, syncs] = least;
        println!(
            "{RUNS} transactions over two ranges: {proposals} proposals, {records} records of the log, {syncs} syncs"
        );
        // An entry in each of its two ranges, all of them in one record of the log, which reaches the disk once.
        assert!(proposals <= 2 * RUNS + OWN, "{proposals} proposals in {RUNS} transactions");
        assert!(records <= RUNS + OWN, "{records} records of the log in {RUNS} transactions");
        assert!(syncs <= RUNS + OWN, "{syncs} syncs of the log in {RUNS} transactions");
        drop(client);
        let ended = node.terminate();
        assert!(ended.success(), "{ended}\n{}", node.log_text());
    }
}
