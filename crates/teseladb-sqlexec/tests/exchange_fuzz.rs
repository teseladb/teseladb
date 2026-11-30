//! The receiver of an exchange against damaged frames (025 FR-046, FR-047, FR-055, FR-092,
//! `contracts/exchange-frames.md`): the frames two real senders write, given in their order with some of them
//! changed (rows damaged, a field rewritten, a frame lost, repeated or late), and with attempts ended and replaced
//! at random. Whatever arrives, the receiver keeps a frame, drops it or ends the statement with an error, and never
//! panics; the batches it gives have the exchange's schema.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod common;

use std::time::Instant;

use common::{numbers, numbers_schema};
use teseladb_sqlexec::exchange::{
    BatchFrame, END_OF_SENDER, ExchangeReceiver, ExchangeSender, Partitioning,
};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 20 } else { 5_000 };
const EXCHANGE: u32 = 7;
const SENDERS: u32 = 2;
const CREDIT: u64 = 1 << 16;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// Every frame two senders gather to one receiver, in the order they send them, small frames so that chunks
/// take several: the seed corpus.
fn frames() -> Vec<BatchFrame> {
    let mut out = Vec::new();
    for id in 0..SENDERS {
        let mut sender =
            ExchangeSender::try_new(EXCHANGE, id, 1, Partitioning::Gather, 1, numbers_schema(), 42)
                .expect("a sender");
        sender.set_max_frame_bytes(256);
        sender.grant(0, 1 << 30);
        for (chunk, batch) in numbers(400, 50).into_iter().enumerate() {
            let chunk = u32::try_from(chunk).expect("few chunks");
            sender.push(chunk, &batch).expect("pushed");
            sender.end_chunk(chunk);
        }
        sender.finish();
        while let Some((_, frame)) = sender.next_frame() {
            out.push(frame);
        }
    }
    out
}

/// `frame` with one thing changed.
fn changed(rng: &mut StdRng, frame: &BatchFrame, other: &BatchFrame) -> BatchFrame {
    let mut f = frame.clone();
    match rng.random_range(0..9u8) {
        0 => f.exchange = rng.random_range(0..=EXCHANGE + 1),
        1 => f.sender = rng.random_range(0..=SENDERS),
        2 => f.attempt = *fuzz::pick(rng, &[0, 1, 2, u8::MAX]),
        3 => f.chunk = *fuzz::pick(rng, &[0, 1, other.chunk, END_OF_SENDER, END_OF_SENDER - 1]),
        4 => f.seq = *fuzz::pick(rng, &[0, f.seq + 1, f.seq.saturating_sub(1), u32::MAX]),
        5 => f.last_of_chunk = !f.last_of_chunk,
        6 => f.last_of_sender = !f.last_of_sender,
        7 => f.bytes = Vec::new(),
        _ => f.bytes = fuzz::damage(rng, &frame.bytes, 4, &other.bytes),
    }
    f
}

/// Takes what the receiver gives, checking each batch's schema.
fn drain(receiver: &mut ExchangeReceiver) {
    let _ = receiver.credits();
    while let Some(batch) = receiver.take_batch() {
        assert_eq!(batch.schema(), numbers_schema());
    }
}

#[test]
fn damaged_frames_are_kept_dropped_or_end_the_statement() {
    let frames = frames();
    assert!(frames.len() > 20, "{} frames", frames.len());
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4558_4348,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut receiver =
                ExchangeReceiver::try_new(EXCHANGE, SENDERS, CREDIT, numbers_schema())
                    .expect("a receiver");
            let mut late: Option<BatchFrame> = None;
            for frame in &frames {
                let mut given = vec![frame.clone()];
                if rng.random_bool(0.05) {
                    let other = fuzz::pick(rng, &frames);
                    given = vec![changed(rng, frame, other)];
                } else if rng.random_bool(0.01) {
                    given.clear();
                } else if rng.random_bool(0.01) {
                    given.push(frame.clone());
                } else if rng.random_bool(0.01) {
                    late = Some(frame.clone());
                    given.clear();
                }
                if rng.random_bool(0.02)
                    && let Some(frame) = late.take()
                {
                    given.push(frame);
                }
                for f in given {
                    if receiver.receive(f).is_err() {
                        // The statement ends.
                        return;
                    }
                }
                if rng.random_bool(0.005) {
                    let sender = rng.random_range(0..SENDERS);
                    let _ = receiver.next_attempt(sender);
                } else if rng.random_bool(0.005) {
                    receiver.end_attempt(rng.random_range(0..SENDERS), *fuzz::pick(rng, &[1, 2]));
                }
                if rng.random_bool(0.02) {
                    receiver.pause(rng.random_bool(0.5));
                }
                if rng.random_bool(0.3) {
                    drain(&mut receiver);
                }
            }
            drain(&mut receiver);
            let _ = receiver.is_finished();
        },
    );
}

#[test]
fn the_frames_unchanged_give_every_row_once() {
    let frames = frames();
    let mut receiver =
        ExchangeReceiver::try_new(EXCHANGE, SENDERS, CREDIT, numbers_schema()).expect("a receiver");
    let mut rows = 0;
    for frame in frames {
        receiver.receive(frame).expect("received");
        let _ = receiver.credits();
        while let Some(batch) = receiver.take_batch() {
            rows += batch.num_rows();
        }
    }
    assert!(receiver.is_finished());
    assert_eq!(rows, 400 * SENDERS as usize);
}
