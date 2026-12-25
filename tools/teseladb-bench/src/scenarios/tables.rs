//! What the scenarios over the port of SQL share: a table made afresh, its rows and an operation timed alone.

use std::time::{Duration, Instant};

use teseladb_types::Histogram;

use super::{keep_going, warm_up};
use crate::client::{Client, Failure};

/// At least this many timed runs of an operation, however short the duration.
const MIN_RUNS: u64 = 100;

/// Makes table `name` afresh with `columns`.
pub(crate) fn create(c: &mut Client, name: &str, columns: &str) -> Result<(), Failure> {
    c.run(&format!("drop table if exists {name}"))?;
    c.run(&format!("create table {name} ({columns})"))
}

/// The insert into `name` of rows `rows`, the values of each given by `values` without their parentheses.
pub(crate) fn insert(
    name: &str,
    rows: std::ops::Range<u64>,
    mut values: impl FnMut(u64) -> String,
) -> String {
    let rows: Vec<String> = rows.map(|i| format!("({})", values(i))).collect();
    format!("insert into {name} values {}", rows.join(", "))
}

/// Inserts rows `0..n` into `name`, `batch` in each statement.
pub(crate) fn load(
    c: &mut Client,
    name: &str,
    n: u64,
    batch: u64,
    mut values: impl FnMut(u64) -> String,
) -> Result<(), Failure> {
    let mut i = 0;
    while i < n {
        let end = (i + batch).min(n);
        c.run(&insert(name, i..end, &mut values))?;
        i = end;
    }
    Ok(())
}

/// Times each run of `op` for about `duration`, after `warmup` untimed, at least [`MIN_RUNS`] runs.
pub(crate) fn each(
    warmup: Duration,
    duration: Duration,
    mut op: impl FnMut() -> Result<(), String>,
) -> Result<Histogram, String> {
    warm_up(warmup, &mut op)?;
    let mut h = Histogram::new();
    let start = Instant::now();
    let mut runs = 0;
    while keep_going(runs, MIN_RUNS, start.elapsed() >= duration) {
        let t0 = Instant::now();
        op()?;
        h.record(t0.elapsed().as_nanos() as u64);
        runs += 1;
    }
    Ok(h)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_insert_carries_a_row_for_each_number() {
        assert_eq!(
            insert("t", 3..5, |i| format!("{i}, 'x'")),
            "insert into t values (3, 'x'), (4, 'x')"
        );
    }

    #[test]
    fn an_operation_runs_its_minimum_and_its_error_ends_it() {
        let mut runs = 0;
        let h = each(Duration::ZERO, Duration::ZERO, || {
            runs += 1;
            Ok(())
        });
        assert_eq!((h.unwrap().count(), runs), (MIN_RUNS, MIN_RUNS));
        let failed = each(Duration::ZERO, Duration::ZERO, || Err("broken".to_owned()));
        assert_eq!(failed.unwrap_err(), "broken");
    }
}
