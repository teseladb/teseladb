//! Transfers between the accounts of a table cut in ranges of their own (003 FR-012), in transactions, while another client
//! adds up the balances and reads every row (008 FR-003, FR-022; 005 FR-031). Every read sees the transfers whole, the
//! balances add up to what they started with and each account comes once. Finding F004 of the 026 tester (08-12-2026): from
//! the first second the sums came out as 4,987, 5,046 or 5,006; the same load over one range, or without transactions, showed
//! nothing.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/ranges.rs"]
mod ranges;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{READY, config, local};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};

const ACCOUNTS: u64 = 5;
const BALANCE: u64 = 1000;
/// A range for each account.
const CUTS: [&str; 4] = ["(1)", "(2)", "(3)", "(4)"];
const CORES: u16 = 2;
/// How long the clients run.
const RUN: Duration = Duration::from_secs(45);
/// The symptoms kept to show when the test fails.
const SHOWN: usize = 20;

/// One transfer of `amount` between two accounts: whether it committed. A conflict undoes it.
fn transfer(c: &mut Client, (from, to): (u64, u64), amount: u64) -> bool {
    c.run("begin isolation level repeatable read");
    let went =
        [(from, format!("- {amount}")), (to, format!("+ {amount}"))].iter().all(|(id, by)| {
            c.attempt(&format!("update bank set bal = bal {by} where id = {id}")).is_ok()
        });
    let end = if went { "commit" } else { "rollback" };
    c.attempt(end).is_ok() && went
}

/// A small generator of the transfers, the same in every run.
struct Steps(u64);

impl Steps {
    fn next(&mut self, n: u64) -> u64 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// What one round of reads found wrong, if anything: the sum and count of the balances by group, on their own, by the
/// index of the balances and by a read of every row.
fn read_round(c: &mut Client) -> Vec<String> {
    let mut wrong = Vec::new();
    let want = (ACCOUNTS * BALANCE).to_string();
    let whole = vec![vec![want.clone(), ACCOUNTS.to_string()]];
    for text in [
        "select sum(bal), count(*) from bank group by w",
        "select sum(bal), count(*) from bank",
        "select sum(bal), count(*) from bank where bal > -1000000",
    ] {
        let r = c.attempt(text);
        if r != Ok(whole.clone()) {
            wrong.push(format!("{text}: {r:?}"));
        }
    }
    let r = c.attempt("select id, bal from bank order by id");
    let read = r.as_ref().is_ok_and(|rows| {
        let ids = rows.iter().map(|row| row[0].clone());
        let total: i64 = rows.iter().map(|row| row[1].parse::<i64>().unwrap()).sum();
        ids.eq((0..ACCOUNTS).map(|i| i.to_string())) && total.to_string() == want
    });
    if !read {
        wrong.push(format!("the rows: {r:?}"));
    }
    wrong
}

#[test]
fn transfers_in_transactions_add_up_on_every_read_of_a_table_in_ranges() {
    let cfg = NodeConfig { cores: Some(CORES), admin_listen: Some(local()), ..config(Vec::new()) };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::of(&node);
    c.run("create table bank (id int primary key, w int, bal int)");
    c.run("create index on bank (bal)");
    c.run(&format!(
        "insert into bank select i, 0, {BALANCE} from generate_series(0, {}) i",
        ACCOUNTS - 1
    ));
    let at = node.admin_addr().unwrap().to_string();
    ranges::cut(&at, "bank", &CUTS);
    ranges::spread(&at, "bank", CORES);
    let stop = Arc::new(AtomicBool::new(false));
    let committed = Arc::new(AtomicU64::new(0));
    // Two of them, which also write the same accounts at once.
    let writers = [7, 11].map(|seed| {
        let (stop, committed) = (stop.clone(), committed.clone());
        let mut w = Client::of(&node);
        std::thread::spawn(move || {
            let mut steps = Steps(seed);
            while !stop.load(Ordering::Relaxed) {
                let from = steps.next(ACCOUNTS);
                let to = (from + 1 + steps.next(ACCOUNTS - 1)) % ACCOUNTS;
                if transfer(&mut w, (from, to), steps.next(50) + 1) {
                    committed.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    });
    let (mut rounds, mut symptoms, mut shown) = (0u64, 0, Vec::new());
    let began = Instant::now();
    while began.elapsed() < RUN {
        let wrong = read_round(&mut c);
        rounds += 1;
        symptoms += wrong.len();
        let left = SHOWN - shown.len();
        shown.extend(
            wrong.iter().take(left).map(|w| format!("{:.1} s: {w}", began.elapsed().as_secs_f64())),
        );
    }
    stop.store(true, Ordering::Relaxed);
    writers.into_iter().for_each(|w| w.join().expect("a writer"));
    let transfers = committed.load(Ordering::Relaxed);
    // Once the clients stop, the accounts still add up.
    let last = read_round(&mut c);
    drop(c);
    node.stop();
    assert!(
        symptoms == 0 && last.is_empty(),
        "{symptoms} wrong reads in {rounds} rounds, {transfers} transfers: {shown:#?}; at the end \
         {last:?}"
    );
    assert!(transfers > 100, "only {transfers} transfers committed");
}
