//! `crud` scenario (006 FR-029, SC-004): one prepared statement of each kind over the port of SQL against `--target`
//! or a local cluster of three nodes, one connection, each operation timed alone: inserting a row of 1 KiB (under
//! 350 µs at p50 with three nodes), reading it by its key, updating it and deleting it.

use super::tables::{self, each};
use crate::cli::Args;
use crate::client::{Client, Target, described};
use crate::report::Report;

const TABLE: &str = "crud";
/// SC-004: inserting a row of 1 KiB under 350 µs at p50 with three nodes.
const INSERT_P50_NS: f64 = 350_000.0;
/// The row's padding: with its other columns the row takes 1 KiB.
const PAD: usize = 1000;

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let mut c = Client::connect(target.addr()?)?;
    tables::create(&mut c, TABLE, "id bigint primary key, n bigint not null, pad text not null")?;
    for (name, text) in [
        ("insert", format!("insert into {TABLE} values ($1, 0, $2)")),
        ("select", format!("select * from {TABLE} where id = $1")),
        ("update", format!("update {TABLE} set n = n + 1 where id = $1")),
        ("delete", format!("delete from {TABLE} where id = $1")),
    ] {
        c.prepare(name, &text)?;
    }
    let pad = "x".repeat(PAD);
    let mut written = 0u64;
    let insert = each(args.warmup, args.duration, || {
        written += 1;
        Ok(c.execute("insert", &[&written.to_string(), &pad]).map(drop)?)
    })?;
    let mut report = Report::new("crud");
    report.latency("insert", &insert, Some(INSERT_P50_NS), None);
    let mut k = 0;
    for name in ["select", "update", "delete"] {
        let h = each(args.warmup, args.duration, || {
            k = k % written + 1;
            Ok(c.execute(name, &[&k.to_string()]).map(drop)?)
        })?;
        report.latency(name, &h, None, None);
    }
    report.notes.push(format!("rows of 1 KiB, one connection, {}", described(args)));
    Ok(report)
}
