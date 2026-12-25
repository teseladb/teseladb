//! `ycsb-a` to `ycsb-f` (002 FR-018, FR-019): the YCSB workloads over the port of SQL against `--target`
//! (TeselaDB or the reference server, with the same client) or against a local cluster. The load phase inserts
//! `--records` rows of ten fields of 100 bytes; the timed phase runs the workload's mix of prepared statements with
//! `--concurrency` connections, in a closed loop or at `--rate`.

use super::tables;
use super::ycsb_gen::{AckedCounter, FIELDS, KeyChooser, MAX_SCAN, Op, Rng, Workload, field, key};
use crate::cli::Args;
use crate::client::{Client, Failure, Target, described, literal, number};
use crate::load::{Load, drive};
use crate::report::Report;

/// The table of the records.
const TABLE: &str = "usertable";
/// Records per insert during the load phase.
const LOAD_BATCH: u64 = 1000;
/// Seed of the workers' sources (worker `w` uses `SEED + w`).
const SEED: u64 = 0x5943_5342;
/// The prepared statements of a worker: a record by its key, the records from a key on and a new record. The update of
/// field `n` is [`update_name`].
const READ: &str = "read";
const SCAN: &str = "scan";
const INSERT: &str = "insert";

fn update_name(field: usize) -> String {
    format!("update{field}")
}

fn columns() -> String {
    let fields: Vec<String> = (0..FIELDS).map(|f| format!("field{f} text")).collect();
    format!("ycsb_key text primary key, {}", fields.join(", "))
}

/// The values of record `i`: its key and ten fields of 100 bytes.
fn record(i: u64, rng: &mut Rng) -> Vec<String> {
    std::iter::once(key(i)).chain((0..FIELDS).map(|_| field(rng))).collect()
}

/// A worker's session, with its statements prepared.
fn worker(addr: std::net::SocketAddr) -> Result<Client, String> {
    let mut c = Client::connect(addr)?;
    c.prepare(READ, &format!("select * from {TABLE} where ycsb_key = $1"))?;
    c.prepare(
        SCAN,
        &format!("select * from {TABLE} where ycsb_key >= $1 order by ycsb_key limit $2"),
    )?;
    let params: Vec<String> = (0..=FIELDS).map(|p| format!("${}", p + 1)).collect();
    c.prepare(INSERT, &format!("insert into {TABLE} values ({})", params.join(", ")))?;
    for f in 0..FIELDS {
        let text = format!("update {TABLE} set field{f} = $1 where ycsb_key = $2");
        c.prepare(&update_name(f), &text)?;
    }
    Ok(c)
}

fn update(c: &mut Client, k: &str, rng: &mut Rng) -> Result<(), Failure> {
    let name = update_name(rng.below(FIELDS as u64) as usize);
    c.execute(&name, &[&field(rng), k]).map(drop)
}

/// Runs workload `letter`.
pub fn run(args: &Args, letter: char) -> Result<Report, String> {
    let target = Target::open(args.target.as_deref())?;
    let (out, notes) = run_on(args, letter, &target)?;
    let mut report = Report::new(&format!("ycsb-{letter}"));
    for (kind, h) in &out.latencies {
        report.latency(kind, h, None, None);
    }
    report.push("throughput", "op/s", out.throughput(), None);
    report.push("errors", "op", out.errors as f64, None);
    report.notes.extend(notes);
    report.notes.push(described(args));
    Ok(report)
}

/// Loads the records and runs workload `letter` against `target`: what was measured and the
/// notes that describe it.
pub fn run_on(
    args: &Args,
    letter: char,
    target: &Target,
) -> Result<(crate::load::Outcome, Vec<String>), String> {
    let records = args.records;
    let workload =
        Workload::new(letter, records).ok_or(format!("unknown YCSB workload {letter}"))?;
    let addr = target.addr()?;
    let mut setup = Client::connect(addr)?;
    // With `--skip-load` the run phase reads and writes the records a run before loaded.
    if !args.skip_load {
        tables::create(&mut setup, TABLE, &columns())?;
        let mut rng = Rng::new(SEED);
        tables::load(&mut setup, TABLE, records, LOAD_BATCH, |i| {
            let values: Vec<String> = record(i, &mut rng).iter().map(|v| literal(v)).collect();
            values.join(", ")
        })?;
    }
    // The inserts go on after the records already there: a run before inserted past `records`.
    let first_new = match args.skip_load {
        true => {
            let held = number(&setup.query(&format!("select count(*) from {TABLE}"))?)?;
            records.max(u64::try_from(held).unwrap_or(0))
        }
        false => records,
    };
    let inserted = AckedCounter::new(first_new);
    let load = Load {
        warmup: args.warmup,
        duration: args.duration,
        concurrency: args.concurrency,
        rate: args.rate,
    };
    let out = drive(
        &load,
        |w| Ok((worker(addr)?, Rng::new(SEED + 1 + w as u64))),
        |(c, rng)| {
            let op = workload.next_op(rng);
            // Among the keys whose insert ended, as YCSB's core workload picks them.
            let n = inserted.limit();
            let k = key(workload.keys.next(rng, n));
            match op {
                Op::Read => drop(c.execute(READ, &[&k])?),
                Op::Update => update(c, &k, rng)?,
                Op::Insert => {
                    let next = inserted.next();
                    let values = record(next, rng);
                    let values: Vec<&str> = values.iter().map(String::as_str).collect();
                    let done = c.execute(INSERT, &values);
                    inserted.acknowledge(next);
                    done?;
                }
                Op::Scan => {
                    let limit = (1 + rng.below(MAX_SCAN)).to_string();
                    c.execute(SCAN, &[&k, &limit])?;
                }
                Op::ReadModifyWrite => {
                    c.execute(READ, &[&k])?;
                    update(c, &k, rng)?;
                }
            }
            Ok(op.name())
        },
    )?;
    let mut notes = Vec::new();
    if let Some(e) = &out.first_error {
        notes.push(format!("first error: {e}"));
    }
    let dist = match workload.keys {
        KeyChooser::ScrambledZipfian(_) => "scrambled zipfian",
        KeyChooser::Latest(_) => "latest",
    };
    notes.push(format!(
        "{records} records, {} workers, {}, keys {dist}",
        args.concurrency.max(1),
        args.rate.map_or("closed loop".to_owned(), |r| format!("{r} op/s")),
    ));
    Ok((out, notes))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_record_has_a_value_for_each_column() {
        let values = record(3, &mut Rng::new(1));
        assert_eq!(values.len(), columns().split(", ").count());
        assert_eq!(values[0], key(3));
    }
}
