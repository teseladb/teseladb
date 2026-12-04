//! What the first rows of an order cost, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The top-k alone, driven as a node drives it and without one: ten million events, each with its number and an
//! amount, of which the hundred of the greatest amount are kept, `ORDER BY amount DESC, _id LIMIT 100`, as the
//! top-k of the operator queries. Once as one top-k over all the rows, and once as a node has it: the rows in 53
//! pieces, each with a top-k of its own. The node's top-k took 62 ms of the 89 of its statement (profiled pass
//! `o9-all`): writing the key of every row in the row format was 61 % of the CPU of the statement, and comparing
//! each with the worst row kept another 14 %, for rows of which one in a hundred thousand is kept.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example topk_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::topk::TopK;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

const EVENTS: usize = 10_000_000;
const PIECES: usize = 53;
const BATCH_ROWS: usize = 8192;
const K: usize = 100;
/// The units of a step: what the node gives an operator that does some hundred units a microsecond.
const STEP_UNITS: u64 = 102_400;

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn main() {
    let schema: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new("amount", DataType::Float64, true),
    ]));
    // Amounts from 0.00 to 999.99.
    let batches: Vec<RecordBatch> = (0..EVENTS as u64)
        .step_by(BATCH_ROWS)
        .map(|start| {
            let rows = start..(start + BATCH_ROWS as u64).min(EVENTS as u64);
            let ids: ArrayRef =
                Rc::new(Int64Array::from_iter_values(rows.clone().map(|n| n as i64 + 1)));
            let amounts: ArrayRef = Rc::new(Float64Array::from_iter_values(
                rows.map(|n| (mix(n ^ 0x55) % 100_000) as f64 / 100.0),
            ));
            RecordBatch::try_new(Rc::clone(&schema), vec![ids, amounts]).expect("a batch")
        })
        .collect();
    let order = || {
        vec![
            PhysicalSortExpr {
                expr: col("amount", &schema).expect("amount"),
                options: SortOptions { descending: true, nulls_first: false },
            },
            PhysicalSortExpr {
                expr: col("_id", &schema).expect("_id"),
                options: SortOptions { descending: false, nulls_first: false },
            },
        ]
    };
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(usize::MAX))
        .with_batch_rows(BATCH_ROWS);
    println!("the {K} first of {EVENTS} rows by amount DESC, _id; the fastest of five runs");
    for (name, pieces) in
        [("one top-k over every row", 1), ("a top-k for each of 53 pieces", PIECES)]
    {
        let each = batches.len().div_ceil(pieces);
        let mut best = f64::MAX;
        let mut given = 0;
        for _ in 0..5 {
            let start = Instant::now();
            given = 0;
            for piece in batches.chunks(each) {
                let top = TopK::try_new(order(), Rc::clone(&schema), K).expect("a top-k");
                let source =
                    Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), piece.to_vec())));
                let mut root = Node::new(Box::new(top), vec![source]);
                let out =
                    Driver::with_units(&env, STEP_UNITS).run(&mut root).expect("the run ends");
                given += out.iter().map(RecordBatch::num_rows).sum::<usize>();
            }
            best = best.min(start.elapsed().as_nanos() as f64 / EVENTS as f64);
        }
        println!(
            "   {name:<32} {best:7.2} ns a row   {:6.1} ms   {given} rows",
            best * EVENTS as f64 / 1e6
        );
    }
}
