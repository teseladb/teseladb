//! What a sort would cost done at once, a row in nanoseconds (025 campaign, 0.3.0): an experiment, not the
//! operator.
//!
//! The external sort sorts each batch as it comes and merges the sorted batches, twice: into runs and then the
//! runs. Going through the tree of a merge was 55 % of the CPU of a sort of ten million rows, 82 ns a row
//! (profiled pass `m10-all`), and sorting the batches 12 %. Here the same ten million rows are sorted another way,
//! each step timed: the keys of every batch written in the row format, one entry for each row with the first
//! bytes of its key and where the row is, the entries sorted at once, and the rows gathered in their order. It
//! says whether an order found over the entries, with the rows moved once, is worth an operator of its own.
//!
//! Two ways of sorting the entries are timed. By comparison: the first sixteen bytes of each key as a number, and
//! the whole keys when those are the same. By the bytes of the key: the bytes that are the same in every key are
//! left out, those that differ are the number of the entry, and the entries go to 256 parts by its first byte,
//! each part by its next one, until a part is of a few entries, which are compared.
//!
//! Measured on 4-12-2026, ten million rows of a whole number, a code of two letters and a double, ns a row in all
//! and for the sort alone, one run of each with the machine building:
//!
//! | key                          | compared, in all | its sort | by bytes, in all | its sort | bytes that differ |
//! |------------------------------|------------------|----------|------------------|----------|-------------------|
//! | country, amount DESC, _id    | 204.5            | 161.5    | 63.5             | 18.8     | 13 of 28          |
//! | amount, _id                  | 116.7            | 83.3     | 63.1             | 25.0     | 11 of 18          |
//!
//! Compared at once the entries sort no faster than the operator does, some 125 ns a row in the node. By the bytes
//! that differ the sort is a fifth to a third of that, and what is left is moving the rows, 30 ns, and writing
//! the keys and the numbers of the entries, 9 to 14.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example sort_at_once_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, StringArray};
use teseladb_columns::compute::interleave_record_batch;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::Rows;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::sort::keys::SortKeys;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

const ROWS: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;
const COUNTRIES: [&str; 6] = ["ES", "FR", "PT", "IT", "DE", "UK"];

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The first sixteen bytes of a key as a number that orders as they do, a shorter key filled with zeros.
fn head(row: &[u8]) -> u128 {
    let mut bytes = [0u8; 16];
    let len = row.len().min(16);
    bytes[..len].copy_from_slice(&row[..len]);
    u128::from_be_bytes(bytes)
}

fn batches(schema: &SchemaRef) -> Vec<RecordBatch> {
    (0..ROWS as u64)
        .step_by(BATCH_ROWS)
        .map(|start| {
            let rows = start..(start + BATCH_ROWS as u64).min(ROWS as u64);
            let ids: ArrayRef =
                Rc::new(Int64Array::from_iter_values(rows.clone().map(|n| n as i64 + 1)));
            let countries: ArrayRef = Rc::new(StringArray::from_iter_values(
                rows.clone().map(|n| COUNTRIES[(mix(n) >> 40) as usize % COUNTRIES.len()]),
            ));
            let amounts: ArrayRef = Rc::new(Float64Array::from_iter_values(
                rows.map(|n| (mix(n ^ 9) % 100_000) as f64 / 100.0),
            ));
            RecordBatch::try_new(Rc::clone(schema), vec![ids, countries, amounts]).expect("a batch")
        })
        .collect()
}

/// An entry of the sort by the bytes of the key: the bytes of its key that differ among the keys, sixteen at the
/// most, and where its row is.
#[derive(Clone, Copy)]
struct Entry {
    high: u64,
    low: u64,
    batch: u32,
    row: u32,
}

/// The entries of a part compared, and not sent to parts by a byte: a part of this size is in the first cache.
const COMPARED: usize = 48;

/// The byte `at` of the number of an entry, the first being the one that orders most.
#[inline]
fn byte_of(entry: &Entry, at: usize) -> usize {
    let (word, at) = if at < 8 { (entry.high, at) } else { (entry.low, at - 8) };
    ((word >> (56 - 8 * at)) & 0xFF) as usize
}

/// Sorts `entries` by their numbers from the byte `at` on, the whole keys of `rows` telling those of one number
/// apart when `whole`; `spare` is as long as they are.
fn by_bytes(entries: &mut [Entry], spare: &mut [Entry], at: usize, rows: &[Rows], whole: bool) {
    if entries.len() <= COMPARED || at == 16 {
        entries.sort_unstable_by(|a, b| {
            let order = (a.high, a.low).cmp(&(b.high, b.low));
            let order = if whole && order.is_eq() {
                rows[a.batch as usize]
                    .row(a.row as usize)
                    .cmp(&rows[b.batch as usize].row(b.row as usize))
            } else {
                order
            };
            order.then((a.batch, a.row).cmp(&(b.batch, b.row)))
        });
        return;
    }
    let mut counts = [0_usize; 256];
    for entry in entries.iter() {
        counts[byte_of(entry, at)] += 1;
    }
    if counts.contains(&entries.len()) {
        return by_bytes(entries, spare, at + 1, rows, whole);
    }
    let mut starts = [0_usize; 256];
    let mut next = 0;
    for (start, count) in starts.iter_mut().zip(&counts) {
        *start = next;
        next += count;
    }
    let mut places = starts;
    for entry in entries.iter() {
        let part = byte_of(entry, at);
        spare[places[part]] = *entry;
        places[part] += 1;
    }
    entries.copy_from_slice(spare);
    for (start, count) in starts.iter().zip(&counts) {
        if *count > 1 {
            let part = *start..start + count;
            by_bytes(&mut entries[part.clone()], &mut spare[part], at + 1, rows, whole);
        }
    }
}

/// Sorts the rows of `batches` by `by` at once by the bytes of their keys and says what each step took for a row.
fn measure_by_bytes(
    name: &str,
    by: Vec<PhysicalSortExpr>,
    schema: &SchemaRef,
    batches: &[RecordBatch],
) {
    let keys = SortKeys::try_new(by, schema).expect("keys");
    let start = Instant::now();
    let rows: Vec<Rows> = batches.iter().map(|batch| keys.rows(batch).expect("rows")).collect();
    let written = start.elapsed();
    let start = Instant::now();
    // The bytes that differ among the keys, when the keys are all of one length.
    let width = rows[0].row(0).data().len();
    let (mut all, mut any) = (vec![0xFF_u8; width], vec![0_u8; width]);
    let mut one_width = true;
    for rows in &rows {
        for row in 0..rows.num_rows() {
            let data = rows.row(row).data();
            one_width &= data.len() == width;
            for ((all, any), byte) in all.iter_mut().zip(any.iter_mut()).zip(data) {
                *all &= byte;
                *any |= byte;
            }
        }
    }
    let differ: Vec<usize> = if one_width {
        (0..width).filter(|&at| all[at] != any[at]).collect()
    } else {
        (0..width).collect()
    };
    let whole = !one_width || differ.len() > 16;
    let mut entries: Vec<Entry> = Vec::with_capacity(ROWS);
    for (batch, rows) in rows.iter().enumerate() {
        for row in 0..rows.num_rows() {
            let data = rows.row(row).data();
            let mut number = [0_u8; 16];
            for (byte, &at) in number.iter_mut().zip(&differ) {
                *byte = data.get(at).copied().unwrap_or(0);
            }
            let number = u128::from_be_bytes(number);
            entries.push(Entry {
                high: (number >> 64) as u64,
                low: number as u64,
                batch: batch as u32,
                row: row as u32,
            });
        }
    }
    let numbered = start.elapsed();
    let start = Instant::now();
    let mut spare = entries.clone();
    by_bytes(&mut entries, &mut spare, 0, &rows, whole);
    drop(spare);
    let sorted = start.elapsed();
    // The order is that of the whole keys.
    let in_order = entries.windows(2).step_by(997).all(|pair| {
        rows[pair[0].batch as usize].row(pair[0].row as usize)
            <= rows[pair[1].batch as usize].row(pair[1].row as usize)
    });
    assert!(in_order, "the entries are not in the order of their keys");
    let start = Instant::now();
    let all: Vec<&RecordBatch> = batches.iter().collect();
    let mut given = 0;
    let mut indices: Vec<(usize, usize)> = Vec::with_capacity(BATCH_ROWS);
    for chunk in entries.chunks(BATCH_ROWS) {
        indices.clear();
        indices.extend(chunk.iter().map(|entry| (entry.batch as usize, entry.row as usize)));
        let out = interleave_record_batch(&all, &indices).expect("the rows of a batch");
        given += std::hint::black_box(out).num_rows();
    }
    let gathered = start.elapsed();
    let each = |took: std::time::Duration| took.as_nanos() as f64 / ROWS as f64;
    let total = each(written) + each(numbered) + each(sorted) + each(gathered);
    println!(
        "   {name:<28} keys {:6.2}   bytes {:6.2}   sort {:6.2}   rows {:6.2}   in all {total:7.2} ns a row   {:6.0} ms   {} of {width} bytes differ   {given} rows",
        each(written),
        each(numbered),
        each(sorted),
        each(gathered),
        total * ROWS as f64 / 1e6,
        differ.len()
    );
}

/// Sorts the rows of `batches` by `by` at once and says what each step took for a row.
fn measure(name: &str, by: Vec<PhysicalSortExpr>, schema: &SchemaRef, batches: &[RecordBatch]) {
    let keys = SortKeys::try_new(by, schema).expect("keys");
    let start = Instant::now();
    let rows: Vec<Rows> = batches.iter().map(|batch| keys.rows(batch).expect("rows")).collect();
    let mut entries: Vec<(u128, u32, u32)> = Vec::with_capacity(ROWS);
    for (batch, rows) in rows.iter().enumerate() {
        for row in 0..rows.num_rows() {
            entries.push((head(rows.row(row).data()), batch as u32, row as u32));
        }
    }
    let written = start.elapsed();
    let start = Instant::now();
    entries.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| {
                rows[a.1 as usize].row(a.2 as usize).cmp(&rows[b.1 as usize].row(b.2 as usize))
            })
            .then((a.1, a.2).cmp(&(b.1, b.2)))
    });
    let sorted = start.elapsed();
    let start = Instant::now();
    let all: Vec<&RecordBatch> = batches.iter().collect();
    let mut given = 0;
    let mut indices: Vec<(usize, usize)> = Vec::with_capacity(BATCH_ROWS);
    for chunk in entries.chunks(BATCH_ROWS) {
        indices.clear();
        indices.extend(chunk.iter().map(|entry| (entry.1 as usize, entry.2 as usize)));
        let out = interleave_record_batch(&all, &indices).expect("the rows of a batch");
        given += std::hint::black_box(out).num_rows();
    }
    let gathered = start.elapsed();
    let each = |took: std::time::Duration| took.as_nanos() as f64 / ROWS as f64;
    let total = each(written) + each(sorted) + each(gathered);
    println!(
        "   {name:<28} keys {:6.2}   sort {:6.2}   rows {:6.2}   in all {total:7.2} ns a row   {:6.0} ms   {given} rows",
        each(written),
        each(sorted),
        each(gathered),
        total * ROWS as f64 / 1e6
    );
}

fn main() {
    let schema: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new("country", DataType::Utf8, true),
        Field::new("amount", DataType::Float64, true),
    ]));
    let batches = batches(&schema);
    let key = |name: &str, descending: bool| PhysicalSortExpr {
        expr: col(name, &schema).expect("a column of the schema"),
        options: SortOptions { descending, nulls_first: descending },
    };
    println!("{ROWS} rows in batches of {BATCH_ROWS}, sorted at once; a run of each");
    println!("-- the entries compared");
    measure(
        "country, amount DESC, _id",
        vec![key("country", false), key("amount", true), key("_id", false)],
        &schema,
        &batches,
    );
    measure("amount, _id", vec![key("amount", false), key("_id", false)], &schema, &batches);
    println!("-- the entries by the bytes of their keys that differ");
    measure_by_bytes(
        "country, amount DESC, _id",
        vec![key("country", false), key("amount", true), key("_id", false)],
        &schema,
        &batches,
    );
    measure_by_bytes(
        "amount, _id",
        vec![key("amount", false), key("_id", false)],
        &schema,
        &batches,
    );
}
