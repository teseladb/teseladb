//! `aggregate`, `sort` and `group-large` scenarios (010 FR-021, SC-003, SC-004): queries over the port of SQL against
//! `--target` or a local cluster of three nodes, one connection, each statement timed alone.
//!
//! `aggregate` and `sort` read a table of `--records` rows `(id, g, n, pad)` where each value of `g` has 10 rows and
//! `g` has an index. `aggregate` times the query by that index of equality that gives 10 rows (under 500 µs at p50 with
//! three nodes), a grouping of the whole table and a sum over the rows a filter leaves; `sort` times the first 10 by the
//! index and the first 10 by a column without one, both ways.

use std::time::Instant;

use super::tables::{self, each};
use crate::cli::Args;
use crate::client::{Client, Target, context, described, number};
use crate::report::Report;

const TABLE: &str = "query";
/// Rows of each value of `g`.
const PER_GROUP: u64 = 10;
/// SC-004: the query by an index of equality that gives 10 rows under 500 µs at p50.
const EQUALITY_P50_NS: f64 = 500_000.0;
/// Rows of each insert.
const BATCH: u64 = 500;
/// The rows' padding.
const PAD: usize = 200;

/// Writes `records` rows and the index of `g`; the number of values of `g`.
fn load(c: &mut Client, records: u64) -> Result<u64, String> {
    let records = records.max(PER_GROUP);
    tables::create(
        c,
        TABLE,
        "id bigint primary key, g bigint not null, n bigint not null, pad text not null",
    )?;
    let pad = "x".repeat(PAD);
    tables::load(c, TABLE, records, BATCH, |i| {
        format!("{i}, {}, {}, '{pad}'", i / PER_GROUP, i.wrapping_mul(7919) % records)
    })?;
    c.run(&format!("create index on {TABLE} (g)"))?;
    c.run(&format!("analyze {TABLE}"))?;
    Ok(records / PER_GROUP)
}

fn note(args: &Args) -> String {
    format!("{} rows, 10 per value of g, one connection, {}", args.records, described(args))
}

/// The `aggregate` scenario.
pub fn run_aggregate(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let mut c = Client::connect(target.addr()?)?;
    let groups = load(&mut c, args.records)?;
    c.prepare("equality", &format!("select * from {TABLE} where g = $1"))?;
    c.prepare("filtered", &format!("select sum(n) from {TABLE} where g < $1"))?;
    let mut k = 0;
    let equality = each(args.warmup, args.duration, || {
        k = (k + 1) % groups;
        Ok(c.execute("equality", &[&k.to_string()]).map(drop)?)
    })?;
    let text = format!("select g, sum(n) from {TABLE} group by g");
    let group = each(args.warmup, args.duration, || Ok(c.run(&text)?))?;
    let filtered = each(args.warmup, args.duration, || {
        k = (k + 1) % groups;
        Ok(c.execute("filtered", &[&(k + PER_GROUP).to_string()]).map(drop)?)
    })?;
    let mut report = Report::new("aggregate");
    report.latency("equality_10", &equality, Some(EQUALITY_P50_NS), None);
    report.latency("group", &group, None, None);
    report.latency("filtered_sum", &filtered, None, None);
    report.notes.push(note(args));
    Ok(report)
}

/// The `sort` scenario.
pub fn run_sort(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let mut c = Client::connect(target.addr()?)?;
    load(&mut c, args.records)?;
    let mut report = Report::new("sort");
    for (name, order) in
        [("indexed_top10", "g desc"), ("memory_top10", "n"), ("memory_top10_desc", "n desc")]
    {
        let text = format!("select * from {TABLE} order by {order} limit 10");
        let h = each(args.warmup, args.duration, || Ok(c.run(&text)?))?;
        report.latency(name, &h, None, None);
    }
    report.notes.push(note(args));
    Ok(report)
}

/// SC-003: what a node keeps resident per core during a grouping of high cardinality, at most
/// 256 MB.
const RESIDENT_PER_CORE_MB: f64 = 256.0;
/// The padding of a row of the `group-large` scenario: 1 KiB with its other columns.
const LARGE_PAD: usize = 1000;
/// The line of a process's status with its resident memory.
const RESIDENT: &str = "VmRSS:";

/// The resident memory in MB of a process's status page.
fn resident(status: &str) -> Option<f64> {
    let line = status.lines().find_map(|l| l.strip_prefix(RESIDENT))?;
    let kib: f64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib / 1024.0)
}

/// The `group-large` scenario (010 SC-003, T027): `--records` rows of 1 KiB, each with a value of `g` of its own (50 GB
/// with 52 428 800 rows), then one grouping by `g`; the groups must be as many as the rows, and the resident memory of
/// each node of the local cluster, which has one core, stays under 256 MB.
pub fn run_group_large(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let mut c = Client::connect(target.addr()?)?;
    tables::create(&mut c, TABLE, "id bigint primary key, g bigint not null, pad text not null")?;
    let pad = "x".repeat(LARGE_PAD);
    let loading = Instant::now();
    tables::load(&mut c, TABLE, args.records, BATCH, |i| format!("{i}, {i}, '{pad}'"))?;
    let loaded = loading.elapsed();
    let start = Instant::now();
    let groups = number(
        &c.query(&format!("select count(*) from (select g from {TABLE} group by g) groups"))?,
    )?;
    let took = start.elapsed();
    if u64::try_from(groups) != Ok(args.records) {
        return Err(format!("the grouping gave {groups} groups of {} rows", args.records));
    }
    let mut report = Report::new("group-large");
    report.push("load_seconds", "s", loaded.as_secs_f64(), None);
    report.push("group_seconds", "s", took.as_secs_f64(), None);
    let mut held = Vec::new();
    for pid in target.pids() {
        let page = format!("/proc/{pid}/status");
        let status = std::fs::read_to_string(&page).map_err(context(&page))?;
        held.push(resident(&status).ok_or(format!("{page} has no {RESIDENT}"))?);
    }
    match held.into_iter().reduce(f64::max) {
        Some(most) => {
            let goal = crate::report::Target::AtMost(RESIDENT_PER_CORE_MB);
            report.push("resident_per_core", "MB", most, Some(goal));
        }
        None => report.notes.push("the memory of a remote server is not read".into()),
    }
    report.notes.push(format!(
        "{} rows of 1 KiB, one group each, {}",
        args.records,
        described(args)
    ));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_resident_memory_is_read_from_a_status_page() {
        assert_eq!(resident("Name:\tx\nVmRSS:\t    2048 kB\nThreads:\t1\n"), Some(2.0));
        assert_eq!(resident("Name:\tx\n"), None);
        assert_eq!(resident("VmRSS:\t x kB\n"), None);
    }
}
