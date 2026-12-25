//! `reference` (002 FR-020, SC-005): the fixed scenario of the hot path that the 10 % rule of the baselines applies to,
//! over the port of SQL against `--target` or a local cluster. Each worker inserts a row of 100 bytes, reads it by its
//! key and queries it by an index of its value (009 T029), one after the other, with prepared statements. The read and
//! the query have to give the row just written: one that does not is an error.

use std::sync::atomic::{AtomicU64, Ordering};

use super::tables;
use super::ycsb_gen::{Rng, field, key};
use crate::cli::Args;
use crate::client::{Client, Rows, Target, described, first};
use crate::load::{Load, drive};
use crate::report::{Report, Target as Goal};

const TABLE: &str = "reference";
/// Seed of the workers' sources (worker `w` uses `SEED + w`).
const SEED: u64 = 0x5245_4645;
/// Kinds of operation in the report, and their prepared statements.
const WRITE: &str = "write";
const READ: &str = "read";
const QUERY: &str = "query";

/// An error unless `rows` give row `id` first: `what` did not find what was written.
fn expect(what: &str, rows: &Rows, id: &str) -> Result<(), String> {
    match first(rows) {
        Some(found) if found == id => Ok(()),
        other => Err(format!("the {what} of row {id} gave {other:?}")),
    }
}

/// What a worker does next: write a row, read it by its key, then query it by its index.
enum Next {
    Write,
    Read(String, String),
    Query(String, String),
}

fn worker(addr: std::net::SocketAddr) -> Result<Client, String> {
    let mut c = Client::connect(addr)?;
    c.prepare(WRITE, &format!("insert into {TABLE} values ($1, $2)"))?;
    c.prepare(READ, &format!("select id, v from {TABLE} where id = $1"))?;
    c.prepare(QUERY, &format!("select id, v from {TABLE} where v = $1 limit 1"))?;
    Ok(c)
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let addr = target.addr()?;
    let mut setup = Client::connect(addr)?;
    tables::create(&mut setup, TABLE, "id text primary key, v text not null")?;
    setup.run(&format!("create index on {TABLE} (v)"))?;
    let next = AtomicU64::new(0);
    let load = Load {
        warmup: args.warmup,
        duration: args.duration,
        concurrency: args.concurrency,
        rate: args.rate,
    };
    let out = drive(
        &load,
        |w| Ok((worker(addr)?, Rng::new(SEED + w as u64), Next::Write)),
        |(c, rng, next_op)| match std::mem::replace(next_op, Next::Write) {
            Next::Write => {
                let id = key(next.fetch_add(1, Ordering::Relaxed));
                let value = field(rng);
                c.execute(WRITE, &[&id, &value])?;
                *next_op = Next::Read(id, value);
                Ok(WRITE)
            }
            Next::Read(id, value) => {
                expect(READ, &c.execute(READ, &[&id])?, &id)?;
                *next_op = Next::Query(id, value);
                Ok(READ)
            }
            Next::Query(id, value) => {
                expect(QUERY, &c.execute(QUERY, &[&value])?, &id)?;
                Ok(QUERY)
            }
        },
    )?;
    let mut report = Report::new("reference");
    for (kind, h) in &out.latencies {
        report.latency(kind, h, None, None);
    }
    report.push("throughput", "op/s", out.throughput(), None);
    report.push("errors", "op", out.errors as f64, Some(Goal::AtMost(0.0)));
    if let Some(e) = &out.first_error {
        report.notes.push(format!("first error: {e}"));
    }
    report.notes.push(format!(
        "{} workers, {}, {}",
        args.concurrency.max(1),
        args.rate.map_or("closed loop".to_owned(), |r| format!("{r} op/s")),
        described(args)
    ));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_steps_must_give_the_row_just_written() {
        let hit = vec![vec![Some("user1".to_owned()), None]];
        assert_eq!(expect(READ, &hit, "user1"), Ok(()));
        let other = expect(QUERY, &hit, "user2").unwrap_err();
        assert!(other.contains("query of row user2"), "{other}");
        assert!(expect(READ, &vec![], "user1").unwrap_err().contains("None"));
    }
}
