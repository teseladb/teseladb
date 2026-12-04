//! What a sort costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The external sort alone, driven as a node drives it and without one: ten million rows like those of the window
//! of the operator queries, sorted by a country, an amount from the largest and an identifier. The sort keeps each
//! batch sorted as it comes and merges them; how many it holds before it merges them into a run decides how many
//! runs the last merge reads at once. It runs here with several limits of memory and with all the memory it asks
//! for: with all of it the node's sort of this window went from 3.2 to 4.2 s (chain `t3e-operators`).
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example sort_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::sort::ExternalSort;
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

const ROWS: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;
const COUNTRIES: [&str; 6] = ["ES", "FR", "PT", "IT", "DE", "UK"];
/// The units of a step: what the node gives an operator that does some hundred units a microsecond.
const STEP_UNITS: u64 = 102_400;

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new("country", DataType::Utf8, true),
        Field::new("amount", DataType::Float64, true),
    ]))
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

/// Sorts `batches` with an operator that may hold `limit` bytes and merges its sorted batches into a run every
/// `run` bytes of them (every `RUN_BYTES` when `None`), and says what a row took.
fn measure(
    name: &str,
    (limit, run): (usize, Option<usize>),
    schema: &SchemaRef,
    batches: &[RecordBatch],
) {
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(usize::MAX))
        .with_batch_rows(BATCH_ROWS)
        .with_operator_memory_limit(limit);
    let key = |name: &str, descending: bool| PhysicalSortExpr {
        expr: col(name, schema).expect("a column of the schema"),
        options: SortOptions { descending, nulls_first: descending },
    };
    let by = vec![key("country", false), key("amount", true), key("_id", false)];
    let sort = ExternalSort::try_new(by, Rc::clone(schema)).expect("a sort");
    let sort = match run {
        Some(bytes) => sort.with_run_bytes(bytes),
        None => sort,
    };
    let source = BatchSource::new(Rc::clone(schema), batches.to_vec());
    let mut root = Node::new(Box::new(sort), vec![Node::leaf(Box::new(source))]);
    let mut driver = Driver::with_units(&env, STEP_UNITS);
    let start = Instant::now();
    let out = driver.run(&mut root).expect("the run ends");
    let nanos = start.elapsed().as_nanos() as f64 / ROWS as f64;
    let rows: usize = out.iter().map(RecordBatch::num_rows).sum();
    println!(
        "   {name:<22} {nanos:7.2} ns a row   {:6.0} ms   {rows} rows, {} MiB spilled",
        nanos * ROWS as f64 / 1e6,
        driver.store.written_bytes >> 20
    );
}

fn main() {
    let schema = schema();
    let batches = batches(&schema);
    println!("{ROWS} rows in batches of {BATCH_ROWS}, one run of each");
    for mebibytes in [16, 32, 100, 400] {
        measure(&format!("{mebibytes} MiB"), (mebibytes << 20, None), &schema, &batches);
    }
    measure("all the memory", (usize::MAX, None), &schema, &batches);
    println!("with all the memory, by the bytes of sorted batches merged into a run");
    for mebibytes in [12, 25, 50, 200, 400] {
        let run = Some(mebibytes << 20);
        measure(&format!("runs of {mebibytes} MiB"), (usize::MAX, run), &schema, &batches);
    }
    measure("one run at the end", (usize::MAX, Some(usize::MAX)), &schema, &batches);
}
