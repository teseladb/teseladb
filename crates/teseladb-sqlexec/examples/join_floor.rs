//! What a hash join costs, a probe row in nanoseconds (025 campaign, 0.3.0).
//!
//! The hash join alone, driven as a node drives it and without one, over rows like those of the operator queries:
//! ten million events that each find their user among a million, and their session among five million. The build
//! side has one row for each key, as the table a foreign key names does. Each join runs with all the memory it asks
//! for and with 100 MiB, the limit an operator had by default, past which it spills its stretches and joins them
//! after.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example join_floor
//! ```
//!
//! With the name of one of its lines, only that one runs, and with a number after it as many times instead of
//! three: long enough for a sampling profiler to see where its rows spend their time.

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::join::{BoundsTracker, BuildSide, HashJoin, JoinType};
use teseladb_sqlexec::operator::{OPERATOR_MEMORY_LIMIT, Operator, StatementEnv};
use teseladb_sqlexec::source::BatchSource;

const EVENTS: usize = 10_000_000;
const USERS: usize = 1_000_000;
const SESSIONS: usize = 5_000_000;
const BATCH_ROWS: usize = 8192;
const SEGMENTS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
/// The units of a step: what the node gives an operator that does some hundred units a microsecond.
const STEP_UNITS: u64 = 102_400;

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

/// Joins `probe` with `build` on their first columns, with an operator that may hold `limit` bytes, and says what a
/// probe row took.
fn measure(name: &str, probe: &[RecordBatch], build: &[RecordBatch], limit: usize) {
    measure_giving(name, probe, build, limit, None);
}

/// The line the command asked for alone, if any, and how many times each line runs.
fn asked() -> (Option<String>, usize) {
    let mut args = std::env::args().skip(1);
    let only = args.next();
    let runs = args.next().and_then(|runs| runs.parse().ok()).unwrap_or(3);
    (only, runs)
}

/// [`measure`] by a join that gives only the columns `only` of its rows when it names some, as one whose next
/// operator reads no other does.
fn measure_giving(
    name: &str,
    probe: &[RecordBatch],
    build: &[RecordBatch],
    limit: usize,
    only: Option<&[usize]>,
) {
    let (line, runs) = asked();
    if line.is_some_and(|line| line != name) {
        return;
    }
    let (left, right) = (probe[0].schema(), build[0].schema());
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(usize::MAX))
        .with_batch_rows(BATCH_ROWS)
        .with_operator_memory_limit(limit);
    let mut best = f64::MAX;
    let mut said = String::new();
    for _ in 0..runs {
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&left),
            Rc::clone(&right),
            vec![0],
            vec![0],
            BuildSide::Right,
        )
        .expect("a join");
        if let Some(only) = only {
            assert!(join.give_only(only), "an inner join gives the columns asked for");
        }
        let sides = vec![
            Node::leaf(Box::new(BatchSource::new(Rc::clone(&left), probe.to_vec()))),
            Node::leaf(Box::new(BatchSource::new(Rc::clone(&right), build.to_vec()))),
        ];
        let mut root = Node::new(Box::new(join), sides);
        let mut driver = Driver::with_units(&env, STEP_UNITS);
        let start = Instant::now();
        let out = driver.run(&mut root).expect("the run ends");
        let nanos = start.elapsed().as_nanos() as f64 / EVENTS as f64;
        let rows: usize = out.iter().map(RecordBatch::num_rows).sum();
        if nanos < best {
            best = nanos;
            said = format!("{rows} rows, {} MiB spilled", driver.store.written_bytes >> 20);
        }
    }
    println!("   {name:<44} {best:7.2} ns a row   {:6.0} ms   {said}", best * EVENTS as f64 / 1e6);
}

/// Takes the bounds of the first column of `build`, the keys of a build side, and says what a build row took.
fn measure_bounds(name: &str, build: &[RecordBatch]) {
    let key = build[0].schema().field(0).clone();
    let rows: usize = build.iter().map(RecordBatch::num_rows).sum();
    let mut best = f64::MAX;
    for _ in 0..3 {
        let mut tracker =
            BoundsTracker::try_new(vec![key.name().clone()], &[key.data_type().clone()])
                .expect("a tracker");
        let start = Instant::now();
        for batch in build {
            tracker.add(&[Rc::clone(batch.column(0))]).expect("taken");
        }
        let bounds = tracker.bounds().expect("bounds");
        assert!(bounds[0].low.is_some());
        best = best.min(start.elapsed().as_nanos() as f64 / rows as f64);
    }
    println!("   {name:<44} {best:7.2} ns a build row   {:6.0} ms", best * rows as f64 / 1e6);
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
    let whole = usize::MAX;
    measure("a million users, all the memory", &by_user, &users, whole);
    measure("a million users, 100 MiB", &by_user, &users, OPERATOR_MEMORY_LIMIT);
    measure("a million users, 32 MiB", &by_user, &users, 32 << 20);
    measure("a million users, 8 MiB", &by_user, &users, 8 << 20);
    measure("five million sessions, all the memory", &by_session, &sessions, whole);
    measure("five million sessions, 100 MiB", &by_session, &sessions, OPERATOR_MEMORY_LIMIT);
    measure("five million sessions, 32 MiB", &by_session, &sessions, 32 << 20);
    measure("five million sessions, 8 MiB", &by_session, &sessions, 8 << 20);
    // What the operator after the join of each of the two operator queries reads: the amount and the segment,
    // and the pages.
    measure_giving("a million users, two columns of four", &by_user, &users, whole, Some(&[1, 3]));
    measure_giving(
        "five million sessions, one column of three",
        &by_session,
        &sessions,
        whole,
        Some(&[2]),
    );
    measure_bounds("the bounds of the keys of five million sessions", &sessions);
}
