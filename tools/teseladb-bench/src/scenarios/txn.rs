//! Transaction scenarios (008), over the port of SQL against `--target` or a local cluster of three nodes:
//!
//! - `txn-readers` (SC-005): 100 readers on 1 000 rows, first with no transaction open, then while ten transactions hold
//!   a write on every row; the readers' p99 may rise by at most one consensus round, which is the p50 of the writes of
//!   one more client to another table while the readers read. Every read has to see the version before the writes held:
//!   a reader never waits for their commit.
//! - `txn` (SC-004): a transaction that updates one row (under 300 µs at p50) and one that updates a row of each of two
//!   tables, each timed from its first statement to its commit.
//! - `contention` (FR-017): `--concurrency` clients that each add one to a random row out of ten in a transaction of
//!   `repeatable read`; the latency of the transactions that commit, the share that aborts on a conflict and the share of
//!   reads that restart for their uncertainty window.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_types::{Histogram, Rng};

use super::tables::{self, each};
use crate::cli::Args;
use crate::client::{Client, Failure, Target, context, described, number};
use crate::load::{Load, drive};
use crate::report::{Report, Target as Goal};

const TABLE: &str = "txn";
/// The second table of `txn`, and that of the writer that times a consensus round in `txn-readers`.
const OTHER: &str = "txn_other";
/// SC-005: the rows the readers read and the transactions hold.
const KEYS: u64 = 1000;
/// SC-005: readers at once.
const READERS: usize = 100;
/// SC-005: transactions that hold the writes, each on `KEYS / HOLDERS` rows.
const HOLDERS: u64 = 10;
/// Rows per insert while loading.
const LOAD_BATCH: u64 = 100;
/// SC-004: a transaction of one row, with the latency of a write: under 300 µs at p50.
const ONE_ROW_P50_NS: f64 = 300_000.0;
/// FR-017: the hot rows of `contention`.
const HOT_KEYS: u64 = 10;
/// The admin port's counter of the reads restarted for their uncertainty window (008 FR-019).
const UNCERTAINTY_RESTARTS: &str = "teseladb_txn_uncertainty_restarts_total";
/// The prepared statements of a worker.
const READ: &str = "read";
const WRITE: &str = "write";
const WRITE_OTHER: &str = "write_other";

/// Table `name` afresh with rows `0..n`, `v` 0 in each.
fn load(c: &mut Client, name: &str, n: u64) -> Result<(), Failure> {
    tables::create(c, name, "id bigint primary key, v bigint not null")?;
    tables::load(c, name, n, LOAD_BATCH, |i| format!("{i}, 0"))
}

/// A session with its statements prepared.
fn worker(addr: SocketAddr) -> Result<Client, String> {
    let mut c = Client::connect(addr)?;
    c.prepare(READ, &format!("select v from {TABLE} where id = $1"))?;
    c.prepare(WRITE, &format!("update {TABLE} set v = v + 1 where id = $1"))?;
    c.prepare(WRITE_OTHER, &format!("update {OTHER} set v = v + 1 where id = $1"))?;
    Ok(c)
}

/// The reads restarted for their uncertainty window on the local cluster's first node, which
/// runs the scenario's transactions, from its administration port's metrics; `None` for a remote
/// server, which has no such port.
fn uncertainty_restarts(target: &Target) -> Result<Option<i64>, String> {
    let Some(admin) = target.admin_addr() else { return Ok(None) };
    let get = teseladb_server::admin_http::Method::Get;
    let metrics = teseladb_server::admin::METRICS;
    let (status, body) =
        teseladb_server::admin_http::request(&admin.to_string(), get, metrics, b"")
            .map_err(context(admin))?;
    restarts(&format!("{admin}{metrics}"), status, &body).map(Some)
}

/// The uncertainty restarts of the answer of metrics page `page` with HTTP `status`.
fn restarts(page: &str, status: u16, body: &[u8]) -> Result<i64, String> {
    if status != 200 {
        return Err(format!("{page} answered {status}"));
    }
    counter(&String::from_utf8_lossy(body), UNCERTAINTY_RESTARTS)
}

/// The value of counter `name` in a page of metrics.
fn counter(page: &str, name: &str) -> Result<i64, String> {
    page.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
        .ok_or_else(|| format!("the metrics have no {name}"))?
        .trim()
        .parse()
        .map_err(|e| format!("{name}: {e}"))
}

/// 100 readers of random rows for `--duration`, and one writer of the rows of [`OTHER`], whose
/// writes are the consensus round under the same load: a read that does not see `v` 0 is an error,
/// since no transaction commits while they read. The reads' and the writes' latencies.
fn readers(args: &Args, addr: SocketAddr, seed: u64) -> Result<(Histogram, Histogram), String> {
    let load =
        Load { warmup: args.warmup, duration: args.duration, concurrency: READERS + 1, rate: None };
    let out = drive(
        &load,
        |w| Ok((worker(addr)?, Rng::new(seed + w as u64), w == READERS)),
        |(c, rng, writer)| {
            let k = rng.range(0, KEYS).to_string();
            if *writer {
                c.execute(WRITE_OTHER, &[&k])?;
                return Ok("write");
            }
            match number(&c.execute(READ, &[&k])?)? {
                0 => Ok("read"),
                v => {
                    Err(format!("row {k} read as v = {v}, not the version before the writes held"))
                }
            }
        },
    )?;
    if let Some(e) = out.first_error {
        return Err(format!("{} operations failed; the first: {e}", out.errors));
    }
    let of = |kind: &str| out.latencies.get(kind).cloned().unwrap_or_default();
    Ok((of("read"), of("write")))
}

/// `txn-readers` (SC-005).
pub fn readers_run(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let addr = target.addr()?;
    let mut c = Client::connect(addr)?;
    load(&mut c, TABLE, KEYS)?;
    load(&mut c, OTHER, KEYS)?;
    let (clean, round) = readers(args, addr, 1)?;
    let per = KEYS / HOLDERS;
    let mut holders = Vec::new();
    for h in 0..HOLDERS {
        let mut holder = Client::connect(addr)?;
        holder.run("begin")?;
        let (from, to) = (h * per, (h + 1) * per);
        holder.run(&format!("update {TABLE} set v = 1 where id >= {from} and id < {to}"))?;
        holders.push(holder);
    }
    let held = readers(args, addr, 1 + READERS as u64);
    // The holders end whatever the readers found; one that is gone ended early and the
    // measure does not hold.
    for holder in &mut holders {
        holder
            .run("rollback")
            .map_err(context("a transaction holding writes ended before the readers"))?;
    }
    let (held, _) = held?;
    let rise = held.percentile(99.0) as f64 - clean.percentile(99.0) as f64;
    let mut report = Report::new("txn-readers");
    report.latency("write", &round, None, None);
    report.latency("read_clean", &clean, None, None);
    report.latency("read_held", &held, None, None);
    let goal = Goal::AtMost(round.percentile(50.0) as f64);
    report.push("read_held.p99_rise", "ns", rise, Some(goal));
    report.notes.push(format!(
        "{READERS} readers on {KEYS} rows, {HOLDERS} transactions holding a write on each, one writer of another \
         table timing the consensus round under the same load, {}",
        described(args)
    ));
    Ok(report)
}

/// `txn` (SC-004).
pub fn run(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let addr = target.addr()?;
    let mut setup = Client::connect(addr)?;
    load(&mut setup, TABLE, KEYS)?;
    load(&mut setup, OTHER, KEYS)?;
    let mut c = worker(addr)?;
    let mut k = 0;
    let mut report = Report::new("txn");
    for (name, writes, goal) in [
        ("one_row", &[WRITE][..], Some(ONE_ROW_P50_NS)),
        ("two_tables", &[WRITE, WRITE_OTHER][..], None),
    ] {
        let h = each(args.warmup, args.duration, || {
            k = (k + 1) % KEYS;
            c.run("begin")?;
            for write in writes {
                c.execute(write, &[&k.to_string()])?;
            }
            Ok(c.run("commit")?)
        })?;
        report.latency(name, &h, goal, None);
    }
    report.notes.push(format!(
        "one connection, from the first statement to the commit, {}",
        described(args)
    ));
    Ok(report)
}

/// Adds one to row `k` in a transaction of its own.
fn add_one(c: &mut Client, k: u64) -> Result<(), Failure> {
    c.run("begin isolation level repeatable read")?;
    c.execute(WRITE, &[&k.to_string()])?;
    c.run("commit")
}

/// `contention` (FR-017).
pub fn contention(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let addr = target.addr()?;
    let mut c = Client::connect(addr)?;
    load(&mut c, TABLE, HOT_KEYS)?;
    load(&mut c, OTHER, HOT_KEYS)?;
    let restarts_before = uncertainty_restarts(&target)?;
    let aborted = AtomicU64::new(0);
    let load = Load {
        warmup: args.warmup,
        duration: args.duration,
        concurrency: args.concurrency.max(1),
        rate: None,
    };
    let out = drive(
        &load,
        |w| Ok((worker(addr)?, Rng::new(w as u64 + 1))),
        |(c, rng)| match add_one(c, rng.range(0, HOT_KEYS)) {
            Ok(()) => Ok("commit"),
            Err(e) if e.conflict() => {
                aborted.fetch_add(1, Ordering::Relaxed);
                c.run("rollback")?;
                Ok("abort")
            }
            Err(e) => Err(e.into()),
        },
    )?;
    if let Some(e) = &out.first_error {
        return Err(format!("{} transactions failed; the first: {e}", out.errors));
    }
    let restarts = match (restarts_before, uncertainty_restarts(&target)?) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };
    let attempts = out.ops.max(1) as f64;
    let mut report = Report::new("contention");
    if let Some(h) = out.latencies.get("commit") {
        report.latency("commit", h, None, None);
    }
    report.push(
        "conflict_aborts",
        "ratio",
        aborted.load(Ordering::Relaxed) as f64 / attempts,
        None,
    );
    match restarts {
        Some(n) => report.push("uncertainty_restarts", "ratio", n as f64 / attempts, None),
        None => report.notes.push("the target does not count uncertainty restarts".into()),
    }
    report.push("throughput", "op/s", out.throughput(), None);
    report.notes.push(format!(
        "{} clients on {HOT_KEYS} rows, {}",
        load.concurrency,
        described(args)
    ));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn counters_are_read_from_a_page_of_metrics() {
        let page = "# HELP teseladb_txn_uncertainty_restarts_total Reads.\n\
                    teseladb_txn_uncertainty_restarts_total_x 9\n\
                    teseladb_txn_uncertainty_restarts_total 42\n";
        assert_eq!(counter(page, UNCERTAINTY_RESTARTS), Ok(42));
        assert!(counter("", UNCERTAINTY_RESTARTS).unwrap_err().contains("have no"));
        let bad = format!("{UNCERTAINTY_RESTARTS} x\n");
        assert!(counter(&bad, UNCERTAINTY_RESTARTS).is_err());
        assert_eq!(restarts("m", 200, page.as_bytes()), Ok(42));
        assert_eq!(restarts("m", 503, page.as_bytes()), Err("m answered 503".into()));
    }

    #[test]
    fn a_remote_server_has_no_restarts_to_read() {
        let remote = Target::open(Some("127.0.0.1:1")).expect("target");
        assert_eq!(uncertainty_restarts(&remote), Ok(None));
    }
}
