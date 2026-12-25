//! `sql-kernels` scenario (025 FR-015): the kernels of `teseladb-columns` over one batch, as a plan runs them.
//!
//! - A filtered aggregation: `x > k` over a column with absent values, the filter that keeps the rows that pass, then
//!   their sum, least and greatest, for integers and for doubles, in batches of 1,024 and of 8,192 rows.
//! - The hash of a key column (025 T049): the column hashing (`create_hashes`) that the hash join uses, and the
//!   aggregation's path, the keys converted to the row format and each row hashed as bytes, for integers and for strings.
//!
//! Each metric is the time per row of one batch (ns/row, the p50 and p99 of the batches); none has a target.

use std::hint::black_box;
use std::time::Instant;

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray,
};
use teseladb_columns::compute::kernels::cmp::gt;
use teseladb_columns::compute::{filter, max, min, sum};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::hash_utils::{RandomState, create_hashes};
use teseladb_types::Histogram;

use super::{keep_going, warm_up};
use crate::cli::Args;
use crate::report::Report;

/// Rows of the data every pass runs over.
const ROWS: usize = 1 << 20;
/// The batch sizes measured: the engine's default and the larger one of the SQL's execution.
const BATCHES: [usize; 2] = [1024, 8192];
/// One value in this many is absent.
const ABSENT_EVERY: u64 = 16;
/// At least this many timed batches per metric, however short the duration.
const MIN_BATCHES: u64 = 200;

/// What the filtered aggregation answers: rows that pass, their sum, least and greatest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Answer<S, T> {
    pub(crate) rows: u64,
    pub(crate) sum: S,
    pub(crate) least: Option<T>,
    pub(crate) greatest: Option<T>,
}

/// A deterministic sequence of values (a linear congruential generator): no randomness from the host.
fn values(seed: u64) -> impl Iterator<Item = (u64, bool)> {
    let mut state = seed;
    std::iter::repeat_with(move || {
        state =
            state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let value = state >> 33;
        (value, !value.is_multiple_of(ABSENT_EVERY))
    })
}

/// `rows` integers between 0 and 999, one in [`ABSENT_EVERY`] absent.
pub(crate) fn int_array(rows: usize, seed: u64) -> Int64Array {
    values(seed).take(rows).map(|(v, here)| here.then_some((v % 1000) as i64)).collect()
}

/// `rows` doubles between 0 and 999.9, one in [`ABSENT_EVERY`] absent.
pub(crate) fn double_array(rows: usize, seed: u64) -> Float64Array {
    values(seed).take(rows).map(|(v, here)| here.then_some((v % 10_000) as f64 / 10.0)).collect()
}

/// The rows of `values` that pass `x > k`.
fn passing<A: Array + 'static>(
    values: &A,
    k: &dyn teseladb_columns::array::Datum,
) -> Result<BooleanArray, String> {
    gt(values, k).map_err(|e| e.to_string())
}

/// The filtered aggregation of integers with `teseladb-columns`' kernels.
pub(crate) fn int_on_array(values: &Int64Array, k: i64) -> Result<Answer<i128, i64>, String> {
    let pass = passing(values, &Int64Array::new_scalar(k))?;
    let kept = filter(values, &pass).map_err(|e| e.to_string())?;
    let kept = kept.as_any().downcast_ref::<Int64Array>().ok_or("the filter changed the type")?;
    Ok(Answer {
        rows: (kept.len() - kept.null_count()) as u64,
        sum: kept.iter().flatten().map(i128::from).sum(),
        least: min(kept),
        greatest: max(kept),
    })
}

/// The filtered aggregation of doubles with `teseladb-columns`' kernels.
pub(crate) fn double_on_array(values: &Float64Array, k: f64) -> Result<Answer<f64, f64>, String> {
    let pass = passing(values, &Float64Array::new_scalar(k))?;
    let kept = filter(values, &pass).map_err(|e| e.to_string())?;
    let kept = kept.as_any().downcast_ref::<Float64Array>().ok_or("the filter changed the type")?;
    Ok(Answer {
        rows: (kept.len() - kept.null_count()) as u64,
        sum: sum(kept).unwrap_or(0.0),
        least: min(kept),
        greatest: max(kept),
    })
}

/// The seed of the hashes measured.
const HASH_SEED: u64 = 42;

/// The hashes of the column hashing (`create_hashes`): what the hash join computes.
pub(crate) fn hash_columns(
    array: &ArrayRef,
    state: &RandomState,
    out: &mut Vec<u64>,
) -> Result<(), String> {
    out.clear();
    out.resize(array.len(), 0);
    create_hashes([array], state, out).map_err(|e| e.to_string())?;
    Ok(())
}

/// The hashes of the aggregation's path: the keys converted to the row format and each row hashed as bytes.
pub(crate) fn hash_rows(
    array: &ArrayRef,
    converter: &RowConverter,
    keyed: &Keyed,
    out: &mut Vec<u64>,
) -> Result<(), String> {
    let rows = converter.convert_columns(std::slice::from_ref(array)).map_err(|e| e.to_string())?;
    out.clear();
    out.extend(rows.iter().map(|row| keyed.bytes(row.data())));
    Ok(())
}

/// The integers of a batch as strings of a dozen bytes, absent where they are: keys of variable length.
pub(crate) fn string_keys(values: &Int64Array) -> StringArray {
    StringArray::from_iter(values.iter().map(|v| v.map(|v| format!("key-{v:08}"))))
}

/// Times `op` once per batch over `batches` until the duration is reached; each sample is ns per row.
fn per_row(
    args: &Args,
    batches: usize,
    rows: usize,
    mut op: impl FnMut(usize) -> Result<(), String>,
) -> Result<Histogram, String> {
    warm_up(args.warmup, || op(0))?;
    let mut h = Histogram::new();
    let start = Instant::now();
    let mut done = 0_u64;
    while keep_going(done, MIN_BATCHES, start.elapsed() >= args.duration) {
        let batch = done as usize % batches;
        let t0 = Instant::now();
        op(batch)?;
        h.record(t0.elapsed().as_nanos() as u64 / rows as u64);
        done += 1;
    }
    Ok(h)
}

/// The hashes of the key columns of batches of `rows` rows, integers and strings, by the two paths (`hash_columns`,
/// `hash_rows`).
fn hash_metrics(
    args: &Args,
    report: &mut Report,
    rows: usize,
    int_arrays: &[Int64Array],
) -> Result<(), String> {
    use teseladb_columns::datatypes::DataType;

    let batches = int_arrays.len();
    let name = |what: &str| format!("sql_kernels.hash.{what}.b{rows}");
    let keyed = Keyed::new(HASH_SEED);
    let state = RandomState::with_seed(HASH_SEED);
    let int_refs: Vec<ArrayRef> =
        int_arrays.iter().map(|a| Rc::new(a.clone()) as ArrayRef).collect();
    let str_refs: Vec<ArrayRef> =
        int_arrays.iter().map(|a| Rc::new(string_keys(a)) as ArrayRef).collect();
    let int_rows =
        RowConverter::new(vec![SortField::new(DataType::Int64)]).map_err(|e| e.to_string())?;
    let str_rows =
        RowConverter::new(vec![SortField::new(DataType::Utf8)]).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(rows);

    let h = per_row(args, batches, rows, |b| {
        hash_columns(&int_refs[b], &state, &mut out)?;
        black_box(&out);
        Ok(())
    })?;
    report.latency(&name("columns.int"), &h, None, None);
    let h = per_row(args, batches, rows, |b| {
        hash_rows(&int_refs[b], &int_rows, &keyed, &mut out)?;
        black_box(&out);
        Ok(())
    })?;
    report.latency(&name("rows.int"), &h, None, None);
    let h = per_row(args, batches, rows, |b| {
        hash_columns(&str_refs[b], &state, &mut out)?;
        black_box(&out);
        Ok(())
    })?;
    report.latency(&name("columns.str"), &h, None, None);
    let h = per_row(args, batches, rows, |b| {
        hash_rows(&str_refs[b], &str_rows, &keyed, &mut out)?;
        black_box(&out);
        Ok(())
    })?;
    report.latency(&name("rows.str"), &h, None, None);
    Ok(())
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let mut report = Report::new("sql-kernels");
    for rows in BATCHES {
        let batches = ROWS / rows;
        let seeds = || (0..batches).map(|b| b as u64 + 1);
        let int_arrays: Vec<Int64Array> = seeds().map(|s| int_array(rows, s)).collect();
        let double_arrays: Vec<Float64Array> = seeds().map(|s| double_array(rows, s)).collect();
        let name = |what: &str| format!("sql_kernels.{what}.b{rows}");

        let h = per_row(args, batches, rows, |b| {
            black_box(int_on_array(&int_arrays[b], black_box(500))?);
            Ok(())
        })?;
        report.latency(&name("columns.int"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(double_on_array(&double_arrays[b], black_box(500.0))?);
            Ok(())
        })?;
        report.latency(&name("columns.double"), &h, None, None);
        hash_metrics(args, &mut report, rows, &int_arrays)?;
    }
    report.notes.push(format!(
        "{ROWS} rows per pass, one value in {ABSENT_EVERY} absent, `x > k` keeps about half; ns per row per batch"
    ));
    report.notes.push(
        "hash: keys between 0 and 999 (and as strings of 12 bytes); columns = create_hashes (hash join), \
         rows = row format + keyed bytes (aggregation)"
            .to_owned(),
    );
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_filtered_aggregation_of_integers_is_that_of_its_rows() {
        for rows in [1, 63, 64, 65, 8192] {
            let array = int_array(rows, 7);
            assert_eq!(array.len(), rows);
            let kept: Vec<i64> = array.iter().flatten().filter(|v| *v > 500).collect();
            let want = Answer {
                rows: kept.len() as u64,
                sum: kept.iter().map(|v| i128::from(*v)).sum(),
                least: kept.iter().min().copied(),
                greatest: kept.iter().max().copied(),
            };
            assert_eq!(int_on_array(&array, 500).unwrap(), want, "{rows} rows");
        }
        assert!(int_array(130, 5).null_count() > 0, "the data has absent values");
    }

    #[test]
    fn the_filtered_aggregation_of_doubles_is_that_of_its_rows() {
        for rows in [1, 63, 64, 65, 1024] {
            let array = double_array(rows, 11);
            let kept: Vec<f64> = array.iter().flatten().filter(|v| *v > 500.0).collect();
            let got = double_on_array(&array, 500.0).unwrap();
            assert_eq!(got.rows, kept.len() as u64);
            assert_eq!(got.least, kept.iter().copied().reduce(f64::min));
            assert_eq!(got.greatest, kept.iter().copied().reduce(f64::max));
            let sum: f64 = kept.iter().sum();
            assert!((got.sum - sum).abs() <= 1e-6 * sum.abs().max(1.0), "{rows} rows");
        }
    }

    #[test]
    fn a_short_run_reports_every_kernel_for_both_batch_sizes() {
        let args = Args {
            scenario: "sql-kernels".into(),
            duration: std::time::Duration::from_millis(5),
            warmup: std::time::Duration::ZERO,
            ..Args::default()
        };
        let r = super::super::run(&args).unwrap();
        for rows in BATCHES {
            for what in [
                "columns.int",
                "columns.double",
                "hash.columns.int",
                "hash.rows.int",
                "hash.columns.str",
                "hash.rows.str",
            ] {
                let name = format!("sql_kernels.{what}.b{rows}.p50");
                assert!(r.metrics.iter().any(|m| m.name == name), "{name}");
            }
        }
    }

    #[test]
    fn both_hash_paths_give_one_hash_per_row_equal_for_equal_keys() {
        use teseladb_columns::datatypes::DataType;

        let rows = 1024;
        let ints = int_array(rows, 9);
        let keyed = Keyed::new(HASH_SEED);
        let state = RandomState::with_seed(HASH_SEED);
        let present: Vec<usize> = (0..rows).filter(|&i| ints.is_valid(i)).collect();
        let (a, b) = present
            .iter()
            .flat_map(|&i| present.iter().map(move |&j| (i, j)))
            .find(|&(i, j)| i < j && ints.value(i) == ints.value(j))
            .expect("1,024 keys under 1,000 repeat");
        let c = present.iter().copied().find(|&k| ints.value(k) != ints.value(a)).expect("another");
        let columns: [(ArrayRef, DataType); 2] = [
            (Rc::new(ints.clone()), DataType::Int64),
            (Rc::new(string_keys(&ints)), DataType::Utf8),
        ];
        for (column, of) in columns {
            let converter = RowConverter::new(vec![SortField::new(of)]).unwrap();
            let (mut on_columns, mut on_rows) = (Vec::new(), Vec::new());
            hash_columns(&column, &state, &mut on_columns).unwrap();
            hash_rows(&column, &converter, &keyed, &mut on_rows).unwrap();
            for hashes in [&on_columns, &on_rows] {
                assert_eq!(hashes.len(), rows);
                assert_eq!(hashes[a], hashes[b]);
                assert_ne!(hashes[a], hashes[c]);
            }
        }
    }
}
