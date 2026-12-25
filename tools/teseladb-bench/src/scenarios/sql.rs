//! `sql` scenario: a statement with a filter and a grouping over `--records` rows, on one connection of the port of SQL
//! against `--target` or a local cluster of three nodes: planned without being run (`explain`), sent as text and prepared.
//! `sql-first` times the first statement of a node over the next ones.

use std::time::Instant;

use teseladb_types::Histogram;

use super::tables::{self, each};
use crate::cli::Args;
use crate::client::{Client, Target, described};
use crate::report::{Report, Target as Goal};

const TABLE: &str = "orders";
/// Rows of each insert.
const BATCH: u64 = 500;
/// The groups of the statement.
const REGIONS: u64 = 7;
/// The statement: a filter and a grouping over one table.
const FILTER_GROUP: &str = "select region, count(*), sum(amount) from orders \
     where amount > 10 and status = 'paid' group by region order by region";

/// plan.md of 025: the first statement of a node (its queues and buffers) costs at most this over the next ones.
const FIRST_EXTRA_NS: f64 = 5_000_000.0;
/// Statements timed after the first one, against which it is measured.
const NEXT_STATEMENTS: usize = 50;
/// Rows of the table of `sql-first`.
const FIRST_ROWS: u64 = 1_000;
/// Cores of the node of `sql-first`.
const FIRST_CORES: u16 = 2;

/// The values of row `i`.
fn row(i: u64) -> String {
    let status = if i.is_multiple_of(3) { "open" } else { "paid" };
    format!("{i}, 'r{}', '{status}', {}", i % REGIONS, i % 101)
}

fn load(c: &mut Client, rows: u64) -> Result<(), String> {
    tables::create(
        c,
        TABLE,
        "id bigint primary key, region text not null, status text not null, amount bigint not null",
    )?;
    tables::load(c, TABLE, rows, BATCH, row)?;
    Ok(c.run(&format!("analyze {TABLE}"))?)
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let mut c = Client::connect(target.addr()?)?;
    load(&mut c, args.records)?;
    let explain = format!("explain {FILTER_GROUP}");
    let planned = each(args.warmup, args.duration, || Ok(c.run(&explain)?))?;
    let sent = each(args.warmup, args.duration, || Ok(c.run(FILTER_GROUP)?))?;
    c.prepare("filter_group", FILTER_GROUP)?;
    let prepared =
        each(args.warmup, args.duration, || Ok(c.execute("filter_group", &[]).map(drop)?))?;
    let mut report = Report::new("sql");
    report.latency("sql.explain_filter_group", &planned, None, None);
    report.latency("sql.filter_group", &sent, None, None);
    report.latency("sql.prepared_filter_group", &prepared, None, None);
    report.notes.push(format!("{} rows, one connection, {}", args.records, described(args)));
    Ok(report)
}

/// `sql-first`: on a node of its own that never ran a statement over a table, the first one's time over the median of the
/// next ones (5 ms at most), with those next ones' latency.
pub fn run_first(_args: &Args) -> Result<Report, String> {
    let target = Target::local(1, FIRST_CORES)?;
    let addr = target.addr()?;
    load(&mut Client::connect(addr)?, FIRST_ROWS)?;
    let mut c = Client::connect(addr)?;
    let mut once = || -> Result<u64, String> {
        let t0 = Instant::now();
        c.run(FILTER_GROUP)?;
        Ok(t0.elapsed().as_nanos() as u64)
    };
    let first = once()?;
    let mut next = Histogram::new();
    for _ in 0..NEXT_STATEMENTS {
        next.record(once()?);
    }
    let extra = first.saturating_sub(next.percentile(50.0));
    let mut report = Report::new("sql-first");
    let goal = Goal::AtMost(FIRST_EXTRA_NS);
    report.push("sql.first_statement_extra", "ns", extra as f64, Some(goal));
    report.latency("sql.next_statement", &next, None, None);
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_rows_hold_what_the_statement_filters_and_groups() {
        assert_eq!(row(3), "3, 'r3', 'open', 3");
        assert_eq!(row(102), "102, 'r4', 'open', 1");
        assert_eq!(row(103), "103, 'r5', 'paid', 2");
    }
}
