//! `sql-kernels` scenario (025 FR-015, research R5): the vector kernels of 010 FR-030 over their own layout and the
//! kernels of `teseladb-columns` over its layout, on the same values, so that the decision of R5 (the kernels of 010
//! move to the layout of `teseladb-columns` only if no measure worsens) is taken from a measure.
//!
//! The work is the one of a filtered aggregation: `x > k` over a column with absent values, then the sum, the least
//! and the greatest of what passes, for integers and for doubles, in batches of 1,024 and of 8,192 rows.
//!
//! - 010's layout (`teseladb_mql::simd`): columns of 64 values with a mask of the present ones; the comparison gives
//!   a mask, and the sum, least and greatest read the column under it.
//! - `teseladb-columns`' layout: one array per batch with its validity bitmap; the comparison gives a boolean
//!   array, the filter keeps the rows that pass and the aggregates read the filtered array, as a plan does.
//! - The conversion of a batch from the first layout to the second, which the table source pays once per block
//!   when the two layouts stay (FR-015).
//! - The hash of a key column (025 T049): the node's keyed hasher word by word over 010's layout; the original's
//!   column hashing (`create_hashes`), which the hash join and the exchange use; and the aggregation's path, the
//!   keys converted to the row format and each row hashed as bytes (`aggregate::groups::KeyRows`), for integers and
//!   for strings.
//!
//! Each metric is the time per row of one batch (ns/row, the p50 and p99 of the batches); none has a target: the
//! comparison between the two layouts is what R5 reads.

use std::hint::black_box;
use std::time::Instant;

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray,
};
use teseladb_columns::buffer::{BooleanBuffer, Buffer, NullBuffer, ScalarBuffer};
use teseladb_columns::compute::kernels::cmp::gt;
use teseladb_columns::compute::{filter, max, min, sum};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_hash::Keyed;
use teseladb_mql::simd::{self, Cmp, Column, LANES};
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

/// The values of a batch in 010's layout: columns of [`LANES`] values and the mask of the present ones.
pub(crate) struct Lanes<T> {
    columns: Vec<Column<T>>,
    present: Vec<u64>,
}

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

/// `rows` integers in 010's layout, between 0 and 999.
pub(crate) fn int_lanes(rows: usize, seed: u64) -> Lanes<i64> {
    lanes(rows, seed, |v| (v % 1000) as i64)
}

/// `rows` doubles in 010's layout, between 0 and 999.9.
pub(crate) fn double_lanes(rows: usize, seed: u64) -> Lanes<f64> {
    lanes(rows, seed, |v| (v % 10_000) as f64 / 10.0)
}

fn lanes<T: Copy + Default>(rows: usize, seed: u64, of: impl Fn(u64) -> T) -> Lanes<T> {
    let chunks = rows.div_ceil(LANES);
    let mut columns = vec![[T::default(); LANES]; chunks];
    let mut present = vec![0_u64; chunks];
    for (i, (value, here)) in values(seed).take(rows).enumerate() {
        columns[i / LANES][i % LANES] = of(value);
        if here {
            present[i / LANES] |= 1 << (i % LANES);
        }
    }
    Lanes { columns, present }
}

/// The validity bitmap of `present` for `rows` rows: both layouts number the rows from the lowest bit, so each mask
/// is eight bytes of the bitmap as they are.
fn validity(present: &[u64], rows: usize) -> NullBuffer {
    let bytes: Vec<u8> = present.iter().flat_map(|mask| mask.to_le_bytes()).collect();
    NullBuffer::new(BooleanBuffer::new(Buffer::from_vec(bytes), 0, rows))
}

/// The batch converted to `teseladb-columns`' layout: the values copied once, the masks taken as the bitmap.
pub(crate) fn int_array(lanes: &Lanes<i64>, rows: usize) -> Int64Array {
    let values: Vec<i64> = lanes.columns.iter().flatten().take(rows).copied().collect();
    Int64Array::new(ScalarBuffer::from(values), Some(validity(&lanes.present, rows)))
}

/// See [`int_array`].
pub(crate) fn double_array(lanes: &Lanes<f64>, rows: usize) -> Float64Array {
    let values: Vec<f64> = lanes.columns.iter().flatten().take(rows).copied().collect();
    Float64Array::new(ScalarBuffer::from(values), Some(validity(&lanes.present, rows)))
}

/// The filtered aggregation of integers with 010's kernels.
pub(crate) fn int_on_lanes(lanes: &Lanes<i64>, k: i64) -> Answer<i128, i64> {
    let mut answer = Answer { rows: 0, sum: 0, least: None, greatest: None };
    for (column, present) in lanes.columns.iter().zip(&lanes.present) {
        let mask = simd::cmp_i64(Cmp::Gt, column, k) & present;
        answer.rows += u64::from(mask.count_ones());
        answer.sum += simd::sum_i64(column, mask);
        answer.least = least(answer.least, simd::extreme_i64(column, mask, false));
        answer.greatest = greatest(answer.greatest, simd::extreme_i64(column, mask, true));
    }
    answer
}

/// The filtered aggregation of doubles with 010's kernels (the values hold no NaN).
pub(crate) fn double_on_lanes(lanes: &Lanes<f64>, k: f64) -> Answer<f64, f64> {
    let mut answer = Answer { rows: 0, sum: 0.0, least: None, greatest: None };
    for (column, present) in lanes.columns.iter().zip(&lanes.present) {
        let mask = simd::cmp_f64(Cmp::Gt, column, k) & present;
        answer.rows += u64::from(mask.count_ones());
        // 010 sums doubles on the scalar path (its kernels sum integers): the sum over the mask, in row order.
        answer.sum += (0..LANES).filter(|i| mask >> i & 1 == 1).map(|i| column[i]).sum::<f64>();
        answer.least = least(answer.least, simd::extreme_f64(column, mask, false).0);
        answer.greatest = greatest(answer.greatest, simd::extreme_f64(column, mask, true).0);
    }
    answer
}

fn least<T: PartialOrd>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b < a { b } else { a }),
        (a, b) => a.or(b),
    }
}

fn greatest<T: PartialOrd>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b > a { b } else { a }),
        (a, b) => a.or(b),
    }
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

/// The hash of each value of 010's layout with the node's keyed hasher, word by word; an absent value hashes as
/// zero, the hash of an absent key.
pub(crate) fn hash_lanes(lanes: &Lanes<i64>, keyed: &Keyed, rows: usize, out: &mut Vec<u64>) {
    out.clear();
    for (column, present) in lanes.columns.iter().zip(&lanes.present) {
        for (i, value) in column.iter().enumerate() {
            out.push(if present >> i & 1 == 1 { keyed.word(*value as u64) } else { 0 });
        }
    }
    out.truncate(rows);
}

/// The hashes of the original's column hashing (`create_hashes`): what the hash join and the exchange compute.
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

/// The hashes of the key columns of batches of `rows` rows: integers on both layouts and strings, by the three
/// paths (`hash_lanes`, `hash_columns`, `hash_rows`).
fn hash_metrics(
    args: &Args,
    report: &mut Report,
    rows: usize,
    ints: &[Lanes<i64>],
    int_arrays: &[Int64Array],
) -> Result<(), String> {
    use teseladb_columns::datatypes::DataType;

    let batches = ints.len();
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
        hash_lanes(&ints[b], &keyed, rows, &mut out);
        black_box(&out);
        Ok(())
    })?;
    report.latency(&name("lanes.int"), &h, None, None);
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
        let ints: Vec<Lanes<i64>> = (0..batches).map(|b| int_lanes(rows, b as u64 + 1)).collect();
        let doubles: Vec<Lanes<f64>> =
            (0..batches).map(|b| double_lanes(rows, b as u64 + 1)).collect();
        let int_arrays: Vec<Int64Array> = ints.iter().map(|l| int_array(l, rows)).collect();
        let double_arrays: Vec<Float64Array> =
            doubles.iter().map(|l| double_array(l, rows)).collect();
        let name = |what: &str| format!("sql_kernels.{what}.b{rows}");

        let h = per_row(args, batches, rows, |b| {
            black_box(int_on_lanes(&ints[b], black_box(500)));
            Ok(())
        })?;
        report.latency(&name("lanes.int"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(int_on_array(&int_arrays[b], black_box(500))?);
            Ok(())
        })?;
        report.latency(&name("columns.int"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(double_on_lanes(&doubles[b], black_box(500.0)));
            Ok(())
        })?;
        report.latency(&name("lanes.double"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(double_on_array(&double_arrays[b], black_box(500.0))?);
            Ok(())
        })?;
        report.latency(&name("columns.double"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(int_array(&ints[b], rows));
            Ok(())
        })?;
        report.latency(&name("convert.int"), &h, None, None);
        let h = per_row(args, batches, rows, |b| {
            black_box(double_array(&doubles[b], rows));
            Ok(())
        })?;
        report.latency(&name("convert.double"), &h, None, None);
        hash_metrics(args, &mut report, rows, &ints, &int_arrays)?;
    }
    report.notes.push(format!(
        "{ROWS} rows per pass, one value in {ABSENT_EVERY} absent, `x > k` keeps about half; ns per row per batch"
    ));
    report.notes.push(
        "hash: keys between 0 and 999 (and as strings of 12 bytes); lanes = keyed word hash over 010's layout, \
         columns = create_hashes (hash join, exchange), rows = row format + keyed bytes (aggregation)"
            .to_owned(),
    );
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn both_layouts_answer_the_same_filtered_aggregation_of_integers() {
        for rows in [1, 63, 64, 65, 1024] {
            let lanes = int_lanes(rows, 7);
            let on_lanes = int_on_lanes(&lanes, 500);
            let on_array = int_on_array(&int_array(&lanes, rows), 500).unwrap();
            assert_eq!(on_lanes, on_array, "{rows} rows");
        }
        let lanes = int_lanes(8192, 3);
        let answer = int_on_lanes(&lanes, 500);
        assert!(answer.rows > 3000 && answer.rows < 5000, "about half pass: {answer:?}");
    }

    #[test]
    fn both_layouts_answer_the_same_filtered_aggregation_of_doubles() {
        for rows in [1, 63, 64, 65, 1024] {
            let lanes = double_lanes(rows, 11);
            let on_lanes = double_on_lanes(&lanes, 500.0);
            let on_array = double_on_array(&double_array(&lanes, rows), 500.0).unwrap();
            assert_eq!(
                (on_lanes.rows, on_lanes.least, on_lanes.greatest),
                (on_array.rows, on_array.least, on_array.greatest)
            );
            assert!(
                (on_lanes.sum - on_array.sum).abs() <= 1e-6 * on_lanes.sum.abs().max(1.0),
                "{rows} rows"
            );
        }
    }

    #[test]
    fn the_conversion_keeps_every_value_and_every_absence() {
        let rows = 130;
        let lanes = int_lanes(rows, 5);
        let array = int_array(&lanes, rows);
        assert_eq!(array.len(), rows);
        for i in 0..rows {
            let present = lanes.present[i / LANES] >> (i % LANES) & 1 == 1;
            assert_eq!(array.is_valid(i), present, "row {i}");
            if present {
                assert_eq!(array.value(i), lanes.columns[i / LANES][i % LANES]);
            }
        }
        assert!(array.null_count() > 0, "the data has absent values");
    }

    #[test]
    fn a_short_run_reports_every_layout_for_both_batch_sizes() {
        let args = Args {
            scenario: "sql-kernels".into(),
            duration: std::time::Duration::from_millis(5),
            warmup: std::time::Duration::ZERO,
            ..Args::default()
        };
        let r = super::super::run(&args).unwrap();
        for rows in BATCHES {
            for what in [
                "lanes.int",
                "columns.int",
                "lanes.double",
                "columns.double",
                "convert.int",
                "convert.double",
                "hash.lanes.int",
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
    fn the_three_hash_paths_give_one_hash_per_row_equal_for_equal_keys() {
        use teseladb_columns::datatypes::DataType;

        let rows = 1024;
        let lanes = int_lanes(rows, 9);
        let ints = int_array(&lanes, rows);
        let keyed = Keyed::new(HASH_SEED);
        let state = RandomState::with_seed(HASH_SEED);
        let int_ref: ArrayRef = Rc::new(ints.clone());
        let str_ref: ArrayRef = Rc::new(string_keys(&ints));
        let int_rows = RowConverter::new(vec![SortField::new(DataType::Int64)]).unwrap();
        let str_rows = RowConverter::new(vec![SortField::new(DataType::Utf8)]).unwrap();

        let mut on_lanes = Vec::new();
        hash_lanes(&lanes, &keyed, rows, &mut on_lanes);
        let mut on_columns = Vec::new();
        hash_columns(&int_ref, &state, &mut on_columns).unwrap();
        let mut on_rows = Vec::new();
        hash_rows(&int_ref, &int_rows, &keyed, &mut on_rows).unwrap();
        let mut str_columns = Vec::new();
        hash_columns(&str_ref, &state, &mut str_columns).unwrap();
        let mut str_on_rows = Vec::new();
        hash_rows(&str_ref, &str_rows, &keyed, &mut str_on_rows).unwrap();
        for hashes in [&on_lanes, &on_columns, &on_rows, &str_columns, &str_on_rows] {
            assert_eq!(hashes.len(), rows);
        }
        // Two rows with the same present key hash alike on every path, and two different keys apart.
        let present: Vec<usize> = (0..rows).filter(|&i| ints.is_valid(i)).collect();
        let (a, b) = present
            .iter()
            .flat_map(|&i| present.iter().map(move |&j| (i, j)))
            .find(|&(i, j)| i < j && ints.value(i) == ints.value(j))
            .expect("1,024 keys under 1,000 repeat");
        let c = present.iter().copied().find(|&k| ints.value(k) != ints.value(a)).expect("another");
        for hashes in [&on_lanes, &on_columns, &on_rows, &str_columns, &str_on_rows] {
            assert_eq!(hashes[a], hashes[b]);
            assert_ne!(hashes[a], hashes[c]);
        }
        assert_eq!(on_lanes[a], keyed.word(ints.value(a) as u64));
    }
}
