//! Transfers between the accounts of a collection created with `create`, whose documents are
//! spread over partitions in ranges of their own (003 FR-012, D-186), in transactions with read
//! concern `snapshot` and write concern `majority`, while another client adds up the balances by
//! MQL and by SQL and reads every document (008 FR-003, FR-022; 005 FR-031). Every read sees
//! the transfers whole, the balances add up to what they started with, each account comes once
//! and every stored document is BSON. Finding F004 of the 026 tester (08-12-2026): from the
//! first second the sums came out as 4,987, 5,046 or 5,006, and after a while the reads failed
//! with «stored document with a broken frame»; the same load on a collection born on its first
//! insert, or without transactions, showed nothing.
#![cfg(target_os = "linux")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{Client, READY, batch, config, ok, wait_sql_ready_with};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::Node;

const DB: &str = "f004";
const BANK: &str = "bank";
const ACCOUNTS: i32 = 5;
const BALANCE: i64 = 1000;
/// How long the clients run.
const RUN: Duration = Duration::from_secs(45);
/// The symptoms kept to show when the test fails.
const SHOWN: usize = 20;

fn account(i: i32) -> String {
    format!("a{i}")
}

fn lsid(n: u8) -> Document {
    Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![n; 16] })
}

/// `$inc` of `bal` by `by` on account `i`, as a statement of transaction `txn`.
fn inc(i: i32, by: i64, txn: i64, first: bool) -> Document {
    let q = Document::new().with("_id", account(i));
    let u = Document::new().with("$inc", Document::new().with("bal", by));
    let cmd = Document::new()
        .with("update", BANK)
        .with("updates", vec![Document::new().with("q", q).with("u", u).into()])
        .with("lsid", lsid(1))
        .with("txnNumber", Value::Int64(txn))
        .with("autocommit", false);
    match first {
        true => cmd
            .with("startTransaction", true)
            .with("readConcern", Document::new().with("level", "snapshot")),
        false => cmd,
    }
}

/// `commitTransaction` or `abortTransaction` of transaction `txn`.
fn end(what: &str, txn: i64) -> Document {
    Document::new()
        .with(what, 1)
        .with("lsid", lsid(1))
        .with("txnNumber", Value::Int64(txn))
        .with("autocommit", false)
        .with("writeConcern", Document::new().with("w", "majority"))
}

/// One transfer of `amount` from account `from` to account `to` in transaction `txn`: whether it
/// committed. A conflict aborts it.
fn transfer(c: &mut Client, (from, to): (i32, i32), amount: i64, txn: i64) -> bool {
    let r = c.run(DB, inc(from, -amount, txn, true));
    let r = match ok(&r) {
        true => c.run(DB, inc(to, amount, txn, false)),
        false => r,
    };
    if ok(&r) {
        let r = c.run("admin", end("commitTransaction", txn));
        return ok(&r);
    }
    let _ = c.run("admin", end("abortTransaction", txn));
    false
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

fn number(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Int32(n)) => Some(i64::from(*n)),
        Some(Value::Int64(n)) => Some(*n),
        Some(Value::Double(x)) => Some(*x as i64),
        _ => None,
    }
}

/// What one round of reads found wrong, if anything: the sum and count of the balances by
/// `$group`, by SQL and by a `find` of every document.
fn read_round(c: &mut Client) -> Vec<String> {
    let mut wrong = Vec::new();
    let want = i64::from(ACCOUNTS) * BALANCE;
    let sum = Document::new().with("$sum", "$bal");
    let group =
        Document::new().with("_id", "$w").with("s", sum).with("n", Document::new().with("$sum", 1));
    let cmd = Document::new()
        .with("aggregate", BANK)
        .with("pipeline", vec![Document::new().with("$group", group).into()])
        .with("cursor", Document::new());
    let r = c.run(DB, cmd);
    match ok(&r) {
        false => wrong.push(format!("$group failed: {r:?}")),
        true => {
            let groups = batch(&r, "firstBatch");
            let g = match groups.first() {
                Some(Value::Document(g)) => (number(g.get("s")), number(g.get("n"))),
                _ => (None, None),
            };
            if groups.len() != 1 || g != (Some(want), Some(i64::from(ACCOUNTS))) {
                wrong.push(format!("$group gave {groups:?}"));
            }
        }
    }
    let sql = "SELECT w, sum(bal) AS s, count(*) AS n FROM bank GROUP BY w";
    let r = c.run(DB, Document::new().with("sql", sql));
    match ok(&r) {
        false => wrong.push(format!("SQL failed: {r:?}")),
        true => {
            let rows = batch(&r, "firstBatch");
            let s = match rows.first() {
                Some(Value::Document(row)) => number(row.get("s")),
                _ => None,
            };
            if rows.len() != 1 || s != Some(want) {
                wrong.push(format!("SQL gave {rows:?}"));
            }
        }
    }
    let r = c.run(DB, Document::new().with("find", BANK).with("filter", Document::new()));
    match ok(&r) {
        false => wrong.push(format!("find failed: {r:?}")),
        true => {
            let docs = batch(&r, "firstBatch");
            let mut ids: Vec<String> = docs
                .iter()
                .filter_map(|d| match d {
                    Value::Document(d) => match d.get("_id") {
                        Some(Value::String(s)) => Some(s.clone()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            let total: i64 = docs
                .iter()
                .filter_map(|d| match d {
                    Value::Document(d) => number(d.get("bal")),
                    _ => None,
                })
                .sum();
            ids.sort_unstable();
            let all: Vec<String> = (0..ACCOUNTS).map(account).collect();
            if ids != all || total != want {
                wrong.push(format!("find gave {ids:?} adding up to {total}"));
            }
        }
    }
    wrong
}

#[test]
fn transfers_in_transactions_add_up_on_every_read_of_a_created_collection() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    assert!(ok(&c.run(DB, Document::new().with("create", BANK))));
    let accounts: Vec<Value> = (0..ACCOUNTS)
        .map(|i| Document::new().with("_id", account(i)).with("w", 0).with("bal", BALANCE).into())
        .collect();
    let r = c.run(DB, Document::new().with("insert", BANK).with("documents", accounts));
    assert!(ok(&r), "{r:?}");
    let stop = Arc::new(AtomicBool::new(false));
    let committed = Arc::new(AtomicU64::new(0));
    let writer = {
        let (stop, committed) = (stop.clone(), committed.clone());
        let mut w = Client::new(&node);
        std::thread::spawn(move || {
            let mut steps = Steps(7);
            let mut txn = 0i64;
            while !stop.load(Ordering::Relaxed) {
                txn += 1;
                let from = i32::try_from(steps.next(5)).unwrap_or(0);
                let to = (from + 1 + i32::try_from(steps.next(4)).unwrap_or(0)) % ACCOUNTS;
                let amount = i64::try_from(steps.next(50)).unwrap_or(0) + 1;
                if transfer(&mut w, (from, to), amount, txn) {
                    committed.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    };
    let (mut rounds, mut symptoms, mut shown) = (0u64, 0u64, Vec::new());
    let began = Instant::now();
    while began.elapsed() < RUN {
        let wrong = read_round(&mut c);
        rounds += 1;
        symptoms += wrong.len() as u64;
        for w in wrong {
            if shown.len() < SHOWN {
                shown.push(format!("{:.1} s: {w}", began.elapsed().as_secs_f64()));
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().expect("the writer");
    let transfers = committed.load(Ordering::Relaxed);
    // Once the clients stop, the accounts still add up.
    let last = read_round(&mut c);
    node.stop();
    assert!(
        symptoms == 0 && last.is_empty(),
        "{symptoms} wrong reads in {rounds} rounds, {transfers} transfers: {shown:#?}; at the end \
         {last:?}"
    );
    assert!(transfers > 100, "only {transfers} transfers committed");
}
