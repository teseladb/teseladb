//! What a join through a direct table would cost, a probe row in nanoseconds (025 campaign, 0.3.0).
//!
//! An experiment and not the operator: the rows of `join_floor`, ten million events that each find their user
//! among a million and their session among five million, joined through a table that is an array with the build
//! row of each key at the place of the key. A build side whose keys are whole numbers, one a row and close
//! together, as the identifiers a foreign key names often are, allows it: no key is hashed, no probe row is taken
//! to the partition of its hash, and the build rows stay in the one batch they are put together in. Each line
//! builds the table and joins: the probe columns go out as they come and the build columns are taken by the rows
//! the table said. The second line of each puts the rows together again in batches of the size of a batch, as an
//! operator whose batches do not depend on its steps does.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example direct_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::cast::AsArray;
use teseladb_columns::array::types::Int64Type;
use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, StringArray, UInt32Array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{concat_batches, take};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;

const EVENTS: usize = 10_000_000;
const USERS: usize = 1_000_000;
const SESSIONS: usize = 5_000_000;
const BATCH_ROWS: usize = 8192;
const SEGMENTS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn schema(fields: &[(&str, DataType)]) -> SchemaRef {
    Rc::new(Schema::new(
        fields.iter().map(|(name, kind)| Field::new(*name, kind.clone(), true)).collect::<Vec<_>>(),
    ))
}

/// `rows` rows in batches, each row's columns made by `columns` from the range of its batch.
fn batches(
    schema: &SchemaRef,
    rows: usize,
    columns: impl Fn(std::ops::Range<u64>) -> Vec<ArrayRef>,
) -> Vec<RecordBatch> {
    (0..rows as u64)
        .step_by(BATCH_ROWS)
        .map(|start| {
            let range = start..(start + BATCH_ROWS as u64).min(rows as u64);
            RecordBatch::try_new(Rc::clone(schema), columns(range)).expect("a batch")
        })
        .collect()
}

/// Joins `probe` with `build` on their first columns through a direct table, and says what a probe row took,
/// the table's making included. With `together` the rows go through a coalescer of batches of [`BATCH_ROWS`].
fn measure(name: &str, probe: &[RecordBatch], build: &[RecordBatch], together: bool) {
    let mut fields: Vec<Field> =
        probe[0].schema().fields().iter().map(|field| field.as_ref().clone()).collect();
    fields.extend(build[0].schema().fields().iter().map(|field| field.as_ref().clone()));
    let joined = Rc::new(Schema::new(fields));
    let mut best = f64::MAX;
    let mut said = String::new();
    for _ in 0..3 {
        let start = Instant::now();
        // The build side in one batch, and the row of each key at the place of the key.
        let whole = concat_batches(&build[0].schema(), build).expect("one batch");
        let keys = whole.column(0).as_primitive::<Int64Type>().values();
        let least = keys.iter().copied().min().unwrap_or(0);
        let most = keys.iter().copied().max().unwrap_or(0);
        let mut table = vec![0_u32; (most - least + 1) as usize];
        for (row, &key) in keys.iter().enumerate() {
            table[(key - least) as usize] = row as u32 + 1;
        }
        let mut coalescer = BatchCoalescer::new(Rc::clone(&joined), BATCH_ROWS);
        let mut rows = 0;
        for batch in probe {
            let keys = batch.column(0).as_primitive::<Int64Type>().values();
            let entries: Vec<u32> = keys
                .iter()
                .map(|&key| {
                    table.get(key.wrapping_sub(least) as u64 as usize).copied().unwrap_or(0)
                })
                .collect();
            assert!(entries.iter().all(|&entry| entry != 0), "every event has its build row here");
            let entries = UInt32Array::from_iter_values(entries.into_iter().map(|entry| entry - 1));
            let mut columns = batch.columns().to_vec();
            for column in whole.columns() {
                columns.push(take(column.as_ref(), &entries, None).expect("taken"));
            }
            let out = RecordBatch::try_new(Rc::clone(&joined), columns).expect("a batch");
            if together {
                coalescer.push_batch(out).expect("pushed");
                while let Some(batch) = coalescer.next_completed_batch() {
                    rows += batch.num_rows();
                }
            } else {
                rows += out.num_rows();
            }
        }
        coalescer.finish_buffered_batch().expect("finished");
        while let Some(batch) = coalescer.next_completed_batch() {
            rows += batch.num_rows();
        }
        let nanos = start.elapsed().as_nanos() as f64 / EVENTS as f64;
        if nanos < best {
            best = nanos;
            said = format!("{rows} rows, a table of {} places", table.len());
        }
    }
    println!("   {name:<52} {best:7.2} ns a row   {:6.0} ms   {said}", best * EVENTS as f64 / 1e6);
}

fn main() {
    let events = schema(&[("user_id", DataType::Int64), ("amount", DataType::Float64)]);
    let by_user = batches(&events, EVENTS, |rows| {
        vec![
            Rc::new(Int64Array::from_iter_values(
                rows.clone().map(|n| 1 + (mix(n) % USERS as u64) as i64),
            )),
            Rc::new(Float64Array::from_iter_values(
                rows.map(|n| (mix(n ^ 7) % 100_000) as f64 / 100.0),
            )),
        ]
    });
    let users = schema(&[("_id", DataType::Int64), ("segment", DataType::Utf8)]);
    let users = batches(&users, USERS, |rows| {
        vec![
            Rc::new(Int64Array::from_iter_values(rows.clone().map(|n| n as i64 + 1))),
            Rc::new(StringArray::from_iter_values(rows.map(|n| SEGMENTS[(mix(n) % 8) as usize]))),
        ]
    });
    let by_session = schema(&[("session_id", DataType::Int64)]);
    let by_session = batches(&by_session, EVENTS, |rows| {
        vec![Rc::new(Int64Array::from_iter_values(
            rows.map(|n| 1 + (mix(n ^ 3) % SESSIONS as u64) as i64),
        ))]
    });
    let sessions = schema(&[("_id", DataType::Int64), ("pages", DataType::Int64)]);
    let sessions = batches(&sessions, SESSIONS, |rows| {
        vec![
            Rc::new(Int64Array::from_iter_values(rows.clone().map(|n| n as i64 + 1))),
            Rc::new(Int64Array::from_iter_values(rows.map(|n| 1 + (mix(n) % 40) as i64))),
        ]
    });
    println!("{EVENTS} probe rows in batches of {BATCH_ROWS}, the fastest of three runs");
    measure("a million users, as the rows come", &by_user, &users, false);
    measure("a million users, in batches put together", &by_user, &users, true);
    measure("five million sessions, as the rows come", &by_session, &sessions, false);
    measure("five million sessions, in batches put together", &by_session, &sessions, true);
}
