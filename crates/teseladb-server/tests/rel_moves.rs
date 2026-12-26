//! Rows that several sessions insert while the range they fall in is cut, goes to another core and takes its neighbour in
//! again (007 FR-011, 033 FR-004). Each session is told that its row is there or that it is not, and what it is told is so.
//! On 26-12-2026 six inserts of a load failed with a key that already existed, 51 ms after the range where the table grew
//! went to another core.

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
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config};
    use crate::procs;
    use crate::rel_client::{Client, first_values, state};

    /// The sessions that insert, and for how long they do while the ranges move.
    const WRITERS: u64 = 8;
    const LASTS: Duration = Duration::from_secs(20);
    /// Between one move of a range and the next.
    const PAUSE: Duration = Duration::from_millis(250);
    /// What tells the marks of a session from those of the others.
    const MARKS: u64 = 1_000_000_000;
    /// What a key that is there already is refused with.
    const UNIQUE_VIOLATION: &str = "23505";

    const ALL_RANGES: &str = "/admin/ranges";
    /// The field of a range that says which core of the node has it.
    const CORE: &str = "core";

    /// The table of the test, in the database every node has.
    fn table() -> String {
        format!("{}.public.events", teseladb_names::SQL_WIRE_DEFAULT_DATABASE)
    }

    /// The path of the administration that lists the ranges of the table.
    fn ranges_path() -> String {
        format!("/admin/ranges?table={}", table())
    }

    /// The path of the administration that cuts the table at a key.
    fn cut_path() -> String {
        format!("/admin/ranges/split?table={}", table())
    }
    const INSERT: &str =
        "insert into events (mark, note) values ($1, 'a note of the event') returning id";

    pub fn main() {
        procs::main(
            &[("a_row_inserted_while_its_range_moves_is_there_once_or_was_refused", check)],
            &[("rel", node)],
        );
    }

    fn node(args: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        let rel = Some(RelPortConfig { addrs: vec![local], tls: None, access });
        NodeConfig { rel, admin_listen: Some(local), ..config(args.join.clone()) }
    }

    /// What the node answers on its port of administration: whether it did it, and what it said.
    fn asked(at: &str, method: Method, path: &str, body: &str) -> (bool, String) {
        let (status, answer) = request(at, method, path, body.as_bytes()).unwrap();
        (status == 200, String::from_utf8(answer).unwrap())
    }

    /// The ranges a list of the administration has, in its order, each with its number and with `field` if it says it.
    fn listed(at: &str, path: &str, field: &str) -> Vec<(u64, Option<u64>)> {
        let (_, said) = asked(at, Method::Get, path, "");
        let said = teseladb_json::parse(said.as_bytes()).expect("a list of ranges");
        let ranges = said.get("ranges").and_then(|ranges| ranges.as_array()).unwrap_or_default();
        let of = |range: &teseladb_json::Value| {
            Some((range.get("_id")?.as_u64()?, range.get(field).and_then(|value| value.as_u64())))
        };
        ranges.iter().filter_map(of).collect()
    }

    /// The ranges that hold the table, in the order of their keys, each with its core. The list of a table does not
    /// say the core of a range: that of the whole cluster does.
    fn ranges(at: &str) -> Vec<(u64, u64)> {
        let cores: BTreeMap<u64, u64> = listed(at, ALL_RANGES, CORE)
            .into_iter()
            .filter_map(|(range, core)| Some((range, core?)))
            .collect();
        let of_table = listed(at, &ranges_path(), CORE);
        of_table.into_iter().filter_map(|(range, _)| Some((range, *cores.get(&range)?))).collect()
    }

    /// What a session did: the marks of the rows it was told are there, and those it was refused, with why.
    #[derive(Default)]
    struct Told {
        there: Vec<u64>,
        refused: Vec<(u64, String)>,
    }

    /// Inserts rows, each with a mark that no other has, until it is told to stop.
    fn insert(at: SocketAddr, writer: u64, last: &AtomicU64, stop: &AtomicBool) -> Told {
        let mut client = Client::new(at);
        assert_eq!(state(&client.prepare("i", INSERT)), None);
        let mut told = Told::default();
        for n in 0.. {
            if stop.load(SeqCst) {
                break;
            }
            let mark = writer * MARKS + n;
            let answer = client.execute("i", &[mark.to_string()]);
            match state(&answer) {
                None => {
                    let id = first_values(&answer).first().and_then(|id| id.parse::<u64>().ok());
                    last.fetch_max(id.expect("the key of the row"), SeqCst);
                    told.there.push(mark);
                }
                Some(code) => told.refused.push((mark, code)),
            }
        }
        told
    }

    /// Cuts the table where it grows, sends the range that grows to the other core and joins it again, until the time
    /// is over: how many times the node did each.
    fn shake(at: &str, last: &AtomicU64) -> [u32; 3] {
        let mut did = [0; 3];
        let until = Instant::now() + LASTS;
        while Instant::now() < until {
            let cut = format!("({})", last.load(SeqCst) + 1);
            did[0] += u32::from(asked(at, Method::Post, &cut_path(), &cut).0);
            std::thread::sleep(PAUSE);
            if let Some((range, core)) = ranges(at).last() {
                let other = format!("/admin/ranges/{range}/relocate?core={}", 1 - core.min(&1));
                did[1] += u32::from(asked(at, Method::Post, &other, "").0);
            }
            std::thread::sleep(PAUSE);
            let held = ranges(at);
            if let [.., (left, _), _] = held[..] {
                let join = format!("/admin/ranges/{left}/merge");
                did[2] += u32::from(asked(at, Method::Post, &join, "").0);
            }
            std::thread::sleep(PAUSE);
        }
        did
    }

    fn check() {
        let mut node = start_self("rel", &[], None, &[]);
        assert!(node.wait_ready(READY));
        let sql = node.rel_addrs()[0];
        let admin = node.admin_addr().unwrap().to_string();
        let mut client = Client::new(sql);
        let table = "create table events (id bigint generated always as identity primary key, \
                     mark bigint not null, note text not null)";
        assert_eq!(state(&client.query(table)), None);

        let (last, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let writers: Vec<_> = (1..=WRITERS)
            .map(|writer| {
                let (last, stop) = (last.clone(), stop.clone());
                std::thread::spawn(move || insert(sql, writer, &last, &stop))
            })
            .collect();
        let [cuts, moves, joins] = shake(&admin, &last);
        stop.store(true, SeqCst);
        let told: Vec<Told> = writers.into_iter().map(|w| w.join().expect("a session")).collect();

        let there: BTreeSet<u64> = told.iter().flat_map(|t| t.there.iter().copied()).collect();
        let refused: Vec<&(u64, String)> = told.iter().flat_map(|t| &t.refused).collect();
        let mut why: BTreeMap<&str, usize> = BTreeMap::new();
        refused.iter().for_each(|(_, code)| *why.entry(code).or_default() += 1);
        println!(
            "{} rows in, {} refused {why:?}, with {cuts} cuts, {moves} moves and {joins} joins",
            there.len(),
            refused.len()
        );
        assert!(
            cuts > 0 && moves > 0 && joins > 0,
            "the ranges did not move: {cuts} cuts, {moves} moves and {joins} joins"
        );

        let marks = client.rows("select mark from events");
        let found: BTreeSet<u64> =
            marks.iter().filter_map(|row| row.first()?.parse().ok()).collect();
        assert_eq!(marks.len(), found.len(), "a mark is there twice");
        // What a session was told is so.
        let lost: Vec<&u64> = there.difference(&found).collect();
        assert!(lost.is_empty(), "rows that were told to be there and are not: {lost:?}");
        let done: Vec<_> = refused.iter().filter(|(mark, _)| found.contains(mark)).collect();
        assert!(done.is_empty(), "rows that were refused and are there: {done:?}");
        // No key is given twice, and nobody does again what it did.
        assert_eq!(why.get(UNIQUE_VIOLATION), None, "keys that were there already: {refused:?}");
        // A range that moves inside its node is nothing that a statement has to know of.
        assert!(refused.is_empty(), "statements refused while their range moved: {why:?}");
        drop(client);
        let ended = node.terminate();
        assert!(ended.success(), "{ended}\n{}", node.log_text());
    }
}
