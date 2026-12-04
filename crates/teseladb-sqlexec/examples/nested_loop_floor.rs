//! What a join without an equality costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The nested loop join alone, driven as a node drives it and without one: a million users, each with a score,
//! joined with the ten ranges of scores of the segments, `score >= lo AND score < hi`, as the join without an
//! equality of the operator queries. Each user is in one range. The node's join took 48 ms for it (profiled pass
//! `t1-all`): asking pair by pair whether each right row's condition admitted each left row was 21 % of the CPU
//! of the statement, the look for floats to normalize of every comparison 10 %, and putting the output together
//! from the two sides and a row of nulls 12 %.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example nested_loop_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Float64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::join::{JoinType, NestedLoopJoin};
use teseladb_sqlexec::operator::{Operator as _, StatementEnv};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{Column, binary};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::expr::Operator;

const USERS: usize = 1_000_000;
const SEGMENTS: usize = 10;
const BATCH_ROWS: usize = 8192;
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
    let users: SchemaRef = Rc::new(Schema::new(vec![Field::new("score", DataType::Float64, true)]));
    let segments: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("name", DataType::Utf8, true),
        Field::new("lo", DataType::Float64, true),
        Field::new("hi", DataType::Float64, true),
    ]));
    // Scores from 0.00 to 999.99 and ten ranges a hundred wide.
    let left: Vec<RecordBatch> = (0..USERS as u64)
        .step_by(BATCH_ROWS)
        .map(|start| {
            let rows = start..(start + BATCH_ROWS as u64).min(USERS as u64);
            let scores: ArrayRef = Rc::new(Float64Array::from_iter_values(
                rows.map(|n| (mix(n) % 100_000) as f64 / 100.0),
            ));
            RecordBatch::try_new(Rc::clone(&users), vec![scores]).expect("a batch")
        })
        .collect();
    let names: ArrayRef =
        Rc::new(StringArray::from_iter_values((0..SEGMENTS).map(|n| format!("s{n}"))));
    let lows: ArrayRef =
        Rc::new(Float64Array::from_iter_values((0..SEGMENTS).map(|n| n as f64 * 100.0)));
    let highs: ArrayRef =
        Rc::new(Float64Array::from_iter_values((0..SEGMENTS).map(|n| (n + 1) as f64 * 100.0)));
    let right =
        RecordBatch::try_new(Rc::clone(&segments), vec![names, lows, highs]).expect("a batch");
    // The columns of a pair: score, then name, lo and hi.
    let pairs = Schema::new(
        users.fields().iter().chain(segments.fields().iter()).cloned().collect::<Vec<_>>(),
    );
    let column = |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(usize::MAX))
        .with_batch_rows(BATCH_ROWS);
    println!("{USERS} rows against {SEGMENTS} ranges, the fastest of five runs");
    // The join as it gives its four columns, and as the operator query has it: the name of the range alone.
    for (name, only) in
        [("score >= lo AND score < hi", None), ("the name alone", Some(&[1_usize][..]))]
    {
        let mut best = f64::MAX;
        let mut given = 0;
        for _ in 0..5 {
            let from = binary(column("score", 0), Operator::GtEq, column("lo", 2), &pairs)
                .expect("a comparison");
            let under = binary(column("score", 0), Operator::Lt, column("hi", 3), &pairs)
                .expect("a comparison");
            let condition = binary(from, Operator::And, under, &pairs).expect("a condition");
            let mut join = NestedLoopJoin::try_new(
                JoinType::Inner,
                Rc::clone(&users),
                Rc::clone(&segments),
                Some(condition),
            )
            .expect("a join");
            if let Some(only) = only {
                assert!(join.give_only(only), "an inner join gives the columns asked for");
            }
            let sides = vec![
                Node::leaf(Box::new(BatchSource::new(Rc::clone(&users), left.clone()))),
                Node::leaf(Box::new(BatchSource::new(Rc::clone(&segments), vec![right.clone()]))),
            ];
            let mut root = Node::new(Box::new(join), sides);
            let mut driver = Driver::with_units(&env, STEP_UNITS);
            let start = Instant::now();
            let out = driver.run(&mut root).expect("the run ends");
            best = best.min(start.elapsed().as_nanos() as f64 / USERS as f64);
            given = out.iter().map(RecordBatch::num_rows).sum();
        }
        println!(
            "   {name:<28} {best:7.2} ns a row   {:6.1} ms   {given} rows",
            best * USERS as f64 / 1e6
        );
    }
}
