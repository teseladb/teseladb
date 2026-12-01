//! The frames of an exchange over several partitions (025 FR-046, FR-047, FR-055, FR-092, `exchange-frames.md`):
//! senders of every partitioning, `hashNullAware` among them, send random chunks (empty ones, keys with nulls, frames
//! cut small) to receivers of up to four partitions, the frames of each sender in its order and those of the senders
//! interleaved at random. A chunk's mark goes only to the partitions that got rows of it, and every receiver ends
//! with every row its partitioning gives it once: a `hashNullAware` exchange gives the rows with a null key and the
//! first row of every batch to every partition and each other row to one. The same frames, changed (a field rewritten,
//! a mark lost, rows damaged), are kept, dropped or end the statement, never panic, and a frame holds at most a bound
//! proportional to its bytes while it is decoded.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_sqlexec::exchange::{
    BatchFrame, END_OF_SENDER, ExchangeReceiver, ExchangeSender, Partitioning,
};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 10 } else { 3_000 };
const EXCHANGE: u32 = 3;
const CREDIT: u64 = 1 << 30;
const SEED: u64 = 0x4e41_5741;
/// The bytes a receiver may hold for each byte of a frame while it decodes it (the rows' columns and their
/// builders), and those it may hold whatever the frame.
const PER_BYTE: usize = 32;
const SLACK: usize = 256 << 10;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// `k`, the key, may be null; `v` names the row.
fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("k", DataType::Int64, true),
        Field::new("v", DataType::Int64, false),
    ]))
}

/// One sender's chunks, each a batch of rows: `(key, row)`.
type Chunks = Vec<Vec<(Option<i64>, i64)>>;

fn batch(rows: &[(Option<i64>, i64)]) -> RecordBatch {
    let k: ArrayRef = Rc::new(Int64Array::from(rows.iter().map(|r| r.0).collect::<Vec<_>>()));
    let v: ArrayRef = Rc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.1)));
    RecordBatch::try_new(schema(), vec![k, v]).expect("a batch")
}

/// Random chunks of numbered rows, some empty, keys from a few values or null.
fn chunks(rng: &mut StdRng, next_row: &mut i64) -> Chunks {
    (0..rng.random_range(1..6usize))
        .map(|_| {
            (0..rng.random_range(0..30usize))
                .map(|_| {
                    let key = (!rng.random_bool(0.15)).then(|| rng.random_range(0..9i64));
                    *next_row += 1;
                    (key, *next_row)
                })
                .collect()
        })
        .collect()
}

fn partitioning(rng: &mut StdRng, partitions: usize) -> Partitioning {
    match rng.random_range(0..5u8) {
        0 | 1 => Partitioning::HashNullAware { keys: vec![0] },
        2 => Partitioning::Hash { keys: vec![0] },
        3 => Partitioning::Broadcast,
        _ => Partitioning::To { partition: rng.random_range(0..partitions + 1) },
    }
}

/// The frames one sender sends each partition, in its order.
fn send(
    rng: &mut StdRng,
    id: u32,
    partitioning: &Partitioning,
    partitions: usize,
    chunks: &Chunks,
) -> Vec<VecDeque<BatchFrame>> {
    let mut sender =
        ExchangeSender::try_new(EXCHANGE, id, 1, partitioning.clone(), partitions, schema(), SEED)
            .expect("a sender");
    sender.set_max_frame_bytes(*fuzz::pick(rng, &[48, 200, 4096, usize::MAX]));
    for partition in 0..partitions {
        sender.grant(partition, CREDIT);
    }
    for (chunk, rows) in chunks.iter().enumerate() {
        let chunk = u32::try_from(chunk).expect("few chunks");
        sender.push(chunk, &batch(rows)).expect("pushed");
        sender.end_chunk(chunk);
    }
    sender.finish();
    let mut out = vec![VecDeque::new(); partitions];
    while let Some((partition, frame)) = sender.next_frame() {
        out[partition].push_back(frame);
    }
    out
}

/// Gives `receiver` its frame, within the bound.
fn receive(receiver: &mut ExchangeReceiver, frame: BatchFrame) -> bool {
    let len = frame.bytes.len();
    let (outcome, peak) = peak_bytes(|| receiver.receive(frame));
    assert_bounded(peak, len, PER_BYTE, SLACK, "a frame of an exchange");
    outcome.is_ok()
}

/// The rows a receiver gives, by their number.
fn rows_of(receiver: &mut ExchangeReceiver) -> Vec<i64> {
    let _ = receiver.credits();
    let mut out = Vec::new();
    while let Some(batch) = receiver.take_batch() {
        assert_eq!(batch.schema(), schema());
        let v = batch.column(1).as_any().downcast_ref::<Int64Array>().expect("v").clone();
        out.extend(v.values().iter().copied());
    }
    out
}

/// One exchange: its partitions, its partitioning, and each sender's chunks and frames to each partition.
struct Exchange {
    partitions: usize,
    partitioning: Partitioning,
    chunks: Vec<Chunks>,
    frames: Vec<Vec<VecDeque<BatchFrame>>>,
}

fn exchange(rng: &mut StdRng) -> Exchange {
    let partitions = rng.random_range(1..5usize);
    let partitioning = partitioning(rng, partitions);
    let mut next_row = 0;
    let chunks: Vec<Chunks> =
        (0..rng.random_range(1..4u32)).map(|_| chunks(rng, &mut next_row)).collect();
    let frames = chunks
        .iter()
        .enumerate()
        .map(|(id, c)| send(rng, id as u32, &partitioning, partitions, c))
        .collect();
    Exchange { partitions, partitioning, chunks, frames }
}

/// A chunk's mark reaches only the partitions that got rows of it; every partition gets one end per sender.
fn check_marks(x: &Exchange) {
    for (sender, by_partition) in x.frames.iter().enumerate() {
        for (partition, frames) in by_partition.iter().enumerate() {
            let with_rows: BTreeSet<u32> =
                frames.iter().filter(|f| !f.bytes.is_empty()).map(|f| f.chunk).collect();
            for frame in frames.iter().filter(|f| f.last_of_chunk) {
                assert!(
                    with_rows.contains(&frame.chunk),
                    "sender {sender} marked chunk {} to partition {partition}, which got none of its rows",
                    frame.chunk
                );
            }
            let ends = frames.iter().filter(|f| f.chunk == END_OF_SENDER).count();
            assert_eq!(ends, 1, "sender {sender} to partition {partition}");
        }
    }
}

/// The rows each partition must get, by the partitioning.
fn expected(x: &Exchange, got: &[Vec<i64>]) {
    let everywhere = |rows: &[(Option<i64>, i64)], at: usize| at == 0 || rows[at].0.is_none();
    let mut total: BTreeMap<i64, usize> = BTreeMap::new();
    for rows in got {
        for v in rows {
            *total.entry(*v).or_insert(0) += 1;
        }
    }
    for (p, rows) in got.iter().enumerate() {
        let unique: BTreeSet<&i64> = rows.iter().collect();
        assert_eq!(unique.len(), rows.len(), "partition {p} got a row twice");
    }
    for chunk in x.chunks.iter().flatten() {
        for (at, &(_, v)) in chunk.iter().enumerate() {
            let count = total.get(&v).copied().unwrap_or(0);
            let want = match &x.partitioning {
                Partitioning::Broadcast => x.partitions,
                Partitioning::HashNullAware { .. } if everywhere(chunk, at) => x.partitions,
                _ => 1,
            };
            assert_eq!(count, want, "row {v} under {:?} over {}", x.partitioning, x.partitions);
        }
    }
    if let Partitioning::To { partition } = x.partitioning {
        let to = partition.min(x.partitions - 1);
        assert!(got.iter().enumerate().all(|(p, rows)| p == to || rows.is_empty()));
    }
}

#[test]
fn the_frames_unchanged_give_each_partition_its_rows_once_and_marks_only_where_rows_went() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4d41_524b,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut x = exchange(rng);
            check_marks(&x);
            let senders = x.chunks.len() as u32;
            let mut got = Vec::new();
            for partition in 0..x.partitions {
                let mut receiver = ExchangeReceiver::try_new(EXCHANGE, senders, CREDIT, schema())
                    .expect("a receiver");
                let mut rows = Vec::new();
                // The senders' frames interleaved, each sender's in its order.
                loop {
                    let ready: Vec<usize> = (0..x.frames.len())
                        .filter(|&s| !x.frames[s][partition].is_empty())
                        .collect();
                    let Some(&sender) = ready.get(rng.random_range(0..ready.len().max(1))) else {
                        break;
                    };
                    let frame = x.frames[sender][partition].pop_front().expect("a frame");
                    assert!(receive(&mut receiver, frame), "an unchanged frame is taken");
                    if rng.random_bool(0.3) {
                        rows.extend(rows_of(&mut receiver));
                    }
                }
                rows.extend(rows_of(&mut receiver));
                assert!(receiver.is_finished(), "partition {partition} ended");
                got.push(rows);
            }
            expected(&x, &got);
        },
    );
}

/// `frame` with one thing changed.
fn changed(rng: &mut StdRng, frame: &BatchFrame, other: &BatchFrame) -> BatchFrame {
    let mut f = frame.clone();
    match rng.random_range(0..8u8) {
        0 => f.sender = rng.random_range(0..4),
        1 => f.attempt = *fuzz::pick(rng, &[0, 1, 2, u8::MAX]),
        2 => f.chunk = *fuzz::pick(rng, &[0, 1, other.chunk, END_OF_SENDER, END_OF_SENDER - 1]),
        3 => {
            f.seq = *fuzz::pick(rng, &[0, f.seq.wrapping_add(1), f.seq.saturating_sub(1), u32::MAX])
        }
        4 => f.last_of_chunk = !f.last_of_chunk,
        5 => f.last_of_sender = !f.last_of_sender,
        6 => f.bytes = Vec::new(),
        _ => f.bytes = fuzz::damage(rng, &frame.bytes, 4, &other.bytes),
    }
    f
}

#[test]
fn changed_frames_are_kept_dropped_or_end_the_statement() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4d41_524c,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let x = exchange(rng);
            let senders = x.chunks.len() as u32;
            let all: Vec<BatchFrame> = x.frames.iter().flatten().flatten().cloned().collect();
            for partition in 0..x.partitions {
                let mut receiver = ExchangeReceiver::try_new(EXCHANGE, senders, CREDIT, schema())
                    .expect("a receiver");
                let frames: Vec<&BatchFrame> =
                    x.frames.iter().flat_map(|by| by[partition].iter()).collect();
                for frame in frames {
                    let given = if rng.random_bool(0.1) {
                        let to = fuzz::pick(rng, &all);
                        changed(rng, frame, to)
                    } else if rng.random_bool(0.02) {
                        continue;
                    } else {
                        frame.clone()
                    };
                    if !receive(&mut receiver, given) {
                        break;
                    }
                    if rng.random_bool(0.01) {
                        let _ = receiver.next_attempt(rng.random_range(0..senders));
                    }
                    if rng.random_bool(0.2) {
                        let _ = rows_of(&mut receiver);
                    }
                }
                let _ = rows_of(&mut receiver);
                let _ = receiver.is_finished();
            }
        },
    );
}
