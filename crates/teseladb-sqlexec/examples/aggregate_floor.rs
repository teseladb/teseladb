//! What grouping costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The hash aggregate alone, driven as a node drives it and without one: ten million rows like those of the
//! operator queries, grouped by keys of three kinds. A key of a number and a text, 4.3 million groups, is the
//! `DISTINCT` of the operator queries, whose table of groups took 81 ns a row in the profiled pass `u1-all`; it runs
//! here with all the memory it asks for and with the default limit of an operator, past which it spills its
//! partitions and merges them back. A number alone is a million groups whose keys the table keeps beside their
//! group, and a text of five values is a table that stays in the cache. The number with the code of the text, a
//! number of five values in its place, is what the same groups cost when no key has a text: a key of one short
//! length, kept in the table beside its group. With a sum, the values of each batch go to the accumulator of its
//! groups: whole while the groups are kept together, which they are while they fit (14.0 ns a row with the groups
//! in the sixteen partitions the aggregation spills one by one, each batch taken apart by the hash of its keys,
//! and 12.2 together).
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example aggregate_floor
//! ```
//!
//! With the name of one of its lines, only that one runs, and with a number after it as many times instead of
//! three: long enough for a sampling profiler to see where its rows spend their time.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example aggregate_floor -- device 200
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray, UInt32Array};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::aggregate::{AggregateMode, HashAggregate};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::{OPERATOR_MEMORY_LIMIT, StatementEnv};
use teseladb_sqlexec::physical_expr::aggregate::AggregateExprBuilder;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlfn::aggregate::sum::sum_udaf;

const ROWS: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;
const USERS: u64 = 1_000_000;
const DEVICES: [&str; 5] = ["mobile", "desktop", "tablet", "tv", "watch"];
/// The units of a step: what the node gives an operator that does some hundred units a microsecond.
const STEP_UNITS: u64 = 102_400;

/// The units of a step of this run: [`STEP_UNITS`], or those `FLOOR_STEP_UNITS` says. A node whose steps are of
/// some thousands of rows cuts each batch in several, and what an operator does once for each step counts more.
fn step_units() -> u64 {
    std::env::var("FLOOR_STEP_UNITS")
        .ok()
        .and_then(|units| units.parse().ok())
        .unwrap_or(STEP_UNITS)
}

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("user_id", DataType::Int64, true),
        Field::new("device", DataType::Utf8, true),
        Field::new("device_code", DataType::UInt32, true),
        Field::new("amount", DataType::Int64, true),
        Field::new("user_and_code", DataType::Int64, true),
        Field::new("user_by_code", DataType::Int64, true),
        Field::new("country", DataType::Utf8, true),
        Field::new("segment", DataType::Utf8, true),
    ]))
}

/// The rows: a user of a million and a device of five, each drawn by the number of the row.
fn batches(schema: &SchemaRef) -> Vec<RecordBatch> {
    (0..ROWS as u64)
        .step_by(BATCH_ROWS)
        .map(|start| {
            let rows = start..(start + BATCH_ROWS as u64).min(ROWS as u64);
            let users: ArrayRef = Rc::new(Int64Array::from_iter_values(
                rows.clone().map(|n| 1 + (mix(n) % USERS) as i64),
            ));
            let devices: ArrayRef = Rc::new(StringArray::from_iter_values(
                rows.clone().map(|n| DEVICES[(mix(mix(n)) >> 40) as usize % DEVICES.len()]),
            ));
            let codes: ArrayRef = Rc::new(UInt32Array::from_iter_values(
                rows.clone().map(|n| ((mix(mix(n)) >> 40) as usize % DEVICES.len()) as u32),
            ));
            let amounts: ArrayRef = Rc::new(Int64Array::from_iter_values(
                rows.clone().map(|n| (mix(n ^ 9) % 100_000) as i64),
            ));
            // The user and the code of the device in one number: the code in its sixteen low bits, and the
            // user times eight plus the code, numbers close together.
            let pair = |n: u64| (1 + mix(n) % USERS, (mix(mix(n)) >> 40) % DEVICES.len() as u64);
            let packed: ArrayRef = Rc::new(Int64Array::from_iter_values(rows.clone().map(|n| {
                let (user, code) = pair(n);
                ((user << 16) | code) as i64
            })));
            let rows_of_batch = rows.clone();
            // One of eight letters.
            let segments: ArrayRef =
                Rc::new(StringArray::from_iter_values(rows.clone().map(|n| {
                    ["a", "b", "c", "d", "e", "f", "g", "h"][(mix(n ^ 6) >> 40) as usize % 8]
                })));
            let dense: ArrayRef = Rc::new(Int64Array::from_iter_values(rows.map(|n| {
                let (user, code) = pair(n);
                (user * 8 + code) as i64
            })));
            // One of two hundred codes of two letters.
            let countries: ArrayRef =
                Rc::new(StringArray::from_iter_values(rows_of_batch.map(|n| {
                    let code = (mix(n ^ 5) >> 40) % 200;
                    String::from_utf8(vec![b'A' + (code / 26) as u8, b'A' + (code % 26) as u8])
                        .expect("two letters")
                })));
            RecordBatch::try_new(
                Rc::clone(schema),
                vec![users, devices, codes, amounts, packed, dense, countries, segments],
            )
            .expect("a batch")
        })
        .collect()
}

/// The line the command asked for alone, if any, and how many times each line runs.
fn asked() -> (Option<String>, usize) {
    let mut args = std::env::args().skip(1);
    let only = args.next();
    let runs = args.next().and_then(|runs| runs.parse().ok()).unwrap_or(3);
    (only, runs)
}

/// Groups `batches` by `keys` with an operator that may hold `limit` bytes, and says what a row took.
fn measure(name: &str, keys: &[&str], limit: usize, schema: &SchemaRef, batches: &[RecordBatch]) {
    measure_with(name, keys, (limit, false), schema, batches);
}

/// [`measure`] with the sum of the amounts of each group when `sum`.
fn measure_with(
    name: &str,
    keys: &[&str],
    (limit, sum): (usize, bool),
    schema: &SchemaRef,
    batches: &[RecordBatch],
) {
    let (only, runs) = asked();
    if only.is_some_and(|only| only != name) {
        return;
    }
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(usize::MAX))
        .with_batch_rows(BATCH_ROWS)
        .with_operator_memory_limit(limit);
    let mut best = f64::MAX;
    let mut said = String::new();
    for _ in 0..runs {
        let group_by = keys
            .iter()
            .map(|key| (col(key, schema).expect("a key of the schema"), (*key).to_owned()))
            .collect();
        let aggregates = match sum {
            true => {
                let amount = col("amount", schema).expect("the amount");
                let total = AggregateExprBuilder::new(sum_udaf(), vec![amount])
                    .schema(Rc::clone(schema))
                    .alias("total")
                    .build()
                    .expect("a sum");
                vec![Rc::new(total)]
            }
            false => Vec::new(),
        };
        let aggregate =
            HashAggregate::try_new(AggregateMode::Single, group_by, aggregates, Rc::clone(schema))
                .expect("an aggregation");
        let source = BatchSource::new(Rc::clone(schema), batches.to_vec());
        let mut root = Node::new(Box::new(aggregate), vec![Node::leaf(Box::new(source))]);
        let mut driver = Driver::with_units(&env, step_units());
        let start = Instant::now();
        let out = driver.run(&mut root).expect("the run ends");
        let nanos = start.elapsed().as_nanos() as f64 / ROWS as f64;
        let groups: usize = out.iter().map(RecordBatch::num_rows).sum();
        if nanos < best {
            best = nanos;
            said = format!("{groups} groups, {} MiB spilled", driver.store.written_bytes >> 20);
        }
    }
    println!("   {name:<46} {best:7.2} ns a row   {:6.0} ms   {said}", best * ROWS as f64 / 1e6);
}

fn main() {
    let schema = schema();
    let batches = batches(&schema);
    println!("{ROWS} rows in batches of {BATCH_ROWS}, the fastest of {} runs", asked().1);
    let whole = usize::MAX;
    measure("user_id and device, all the memory", &["user_id", "device"], whole, &schema, &batches);
    measure(
        "user_id and device, the default limit",
        &["user_id", "device"],
        OPERATOR_MEMORY_LIMIT,
        &schema,
        &batches,
    );
    measure(
        "user_id and the code of device, all the memory",
        &["user_id", "device_code"],
        whole,
        &schema,
        &batches,
    );
    // What the same 4.3 million groups cost as one number: the table of their hashes, and their places.
    measure("user_id and the code in one number", &["user_and_code"], whole, &schema, &batches);
    measure("user_id times eight plus the code", &["user_by_code"], whole, &schema, &batches);
    measure("user_id", &["user_id"], whole, &schema, &batches);
    measure_with("user_id, with a sum", &["user_id"], (whole, true), &schema, &batches);
    measure("device", &["device"], whole, &schema, &batches);
    measure("country", &["country"], whole, &schema, &batches);
    measure("segment", &["segment"], whole, &schema, &batches);
}
