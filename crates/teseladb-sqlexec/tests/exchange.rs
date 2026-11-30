//! The exchange between stages (025 FR-046, FR-047, FR-055, `contracts/exchange-frames.md`): partition by hash,
//! broadcast and gather; credits given back when a batch is kept; a sender without credit stops asking for chunks;
//! a chunk reaches its stage only once whole; a chunk is taken once between two attempts; a gap in a sequence ends
//! the statement.

mod common;

use common::*;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::error::{INTERNAL_ERROR, code_of};
use teseladb_sqlexec::exchange::{BatchFrame, ExchangeReceiver, ExchangeSender, Partitioning};

const CREDIT: u64 = 1 << 20;

fn sender(id: u32, partitioning: Partitioning, partitions: usize) -> ExchangeSender {
    ExchangeSender::try_new(7, id, 1, partitioning, partitions, numbers_schema(), 42)
        .expect("a sender")
}

fn receiver(senders: u32) -> ExchangeReceiver {
    ExchangeReceiver::try_new(7, senders, CREDIT, numbers_schema()).expect("a receiver")
}

/// Every frame a sender can send now, by partition.
fn drain(sender: &mut ExchangeSender) -> Vec<(usize, BatchFrame)> {
    let mut frames = Vec::new();
    while let Some(frame) = sender.next_frame() {
        frames.push(frame);
    }
    frames
}

fn delivered(receiver: &mut ExchangeReceiver) -> Vec<RecordBatch> {
    let mut out = Vec::new();
    while let Some(batch) = receiver.take_batch() {
        out.push(batch);
    }
    out
}

#[test]
fn a_hash_exchange_sends_each_row_to_the_partition_of_its_key_and_every_row_once() {
    let mut sender = sender(0, Partitioning::Hash { keys: vec![1] }, 4);
    let mut receivers: Vec<_> = (0..4).map(|_| receiver(1)).collect();
    for partition in 0..4 {
        sender.grant(partition, CREDIT);
    }
    for (chunk, batch) in numbers(10_000, 1000).into_iter().enumerate() {
        sender.push(chunk as u32, &batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    loop {
        let frames = drain(&mut sender);
        if frames.is_empty() {
            break;
        }
        for (partition, frame) in frames {
            receivers[partition].receive(frame).expect("received");
            for credit in receivers[partition].credits() {
                sender.grant(partition, credit.bytes.into());
            }
        }
    }
    let mut all = Vec::new();
    for receiver in &mut receivers {
        all.extend(ints(&delivered(receiver), 0));
        assert!(receiver.is_finished());
    }
    all.sort();
    assert_eq!(all, (0..10_000).map(Some).collect::<Vec<_>>());
}

#[test]
fn the_same_key_goes_to_one_partition_only() {
    let mut sender = sender(0, Partitioning::Hash { keys: vec![1] }, 3);
    let mut receivers: Vec<_> = (0..3).map(|_| receiver(1)).collect();
    for partition in 0..3 {
        sender.grant(partition, 1 << 30);
    }
    for (chunk, batch) in numbers(7_000, 500).into_iter().enumerate() {
        sender.push(chunk as u32, &batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    for (partition, frame) in drain(&mut sender) {
        receivers[partition].receive(frame).expect("received");
    }
    let mut seen = std::collections::BTreeMap::new();
    for (partition, receiver) in receivers.iter_mut().enumerate() {
        for key in ints(&delivered(receiver), 1) {
            assert_eq!(
                *seen.entry(key).or_insert(partition),
                partition,
                "key {key:?} in two partitions"
            );
        }
    }
    assert_eq!(seen.len(), 7);
}

#[test]
fn a_broadcast_sends_every_row_to_every_partition_and_a_gather_to_one() {
    for (partitioning, partitions) in [(Partitioning::Broadcast, 3), (Partitioning::Gather, 1)] {
        let mut sender = sender(0, partitioning, partitions);
        let mut receivers: Vec<_> = (0..partitions).map(|_| receiver(1)).collect();
        for partition in 0..partitions {
            sender.grant(partition, 1 << 30);
        }
        sender.push(0, &numbers(3000, 3000)[0]).expect("pushed");
        sender.end_chunk(0);
        sender.finish();
        for (partition, frame) in drain(&mut sender) {
            receivers[partition].receive(frame).expect("received");
        }
        for receiver in &mut receivers {
            assert_eq!(rows(&delivered(receiver)), 3000);
        }
    }
}

#[test]
fn a_sender_without_credit_holds_one_batch_per_partition_and_stops_asking_for_chunks() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    assert!(!sender.wants_chunks(), "no credit was granted yet");
    sender.grant(0, 1000);
    assert!(sender.wants_chunks());
    let batches = numbers(5000, 1000);
    sender.push(0, &batches[0]).expect("pushed");
    assert!(sender.next_frame().is_none(), "a batch over the credit waits");
    assert!(!sender.wants_chunks(), "a sender with a waiting batch asks for no more chunks");
    assert_eq!(sender.waiting_frames(), 1);
    sender.grant(0, CREDIT);
    assert!(sender.next_frame().is_some());
    assert!(sender.wants_chunks());
}

#[test]
fn credits_come_back_when_a_batch_is_kept_and_not_while_the_stage_is_over_its_limit() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver = receiver(1);
    sender.grant(0, receiver.initial_credit());
    sender.push(0, &numbers(1000, 1000)[0]).expect("pushed");
    let (_, frame) = sender.next_frame().expect("a frame");
    let bytes = frame.bytes.len() as u64;
    receiver.pause(true);
    receiver.receive(frame).expect("received");
    assert!(receiver.credits().is_empty(), "no credit while the stage is over its limit");
    receiver.pause(false);
    let credits = receiver.credits();
    assert_eq!(credits.iter().map(|credit| u64::from(credit.bytes)).sum::<u64>(), bytes);
    assert_eq!(credits[0].sender, 0);
}

#[test]
fn bytes_over_the_credit_end_the_statement() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver = ExchangeReceiver::try_new(7, 1, 100, numbers_schema()).expect("a receiver");
    sender.grant(0, 1 << 30);
    sender.push(0, &numbers(1000, 1000)[0]).expect("pushed");
    let (_, frame) = sender.next_frame().expect("a frame");
    let error = receiver.receive(frame).expect_err("over the credit");
    assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
}

#[test]
fn a_chunk_reaches_its_stage_only_when_it_arrives_whole() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver = receiver(1);
    sender.grant(0, 1 << 30);
    for batch in numbers(3000, 1000) {
        sender.push(0, &batch).expect("pushed");
    }
    for (_, frame) in drain(&mut sender) {
        receiver.receive(frame).expect("received");
    }
    assert!(receiver.take_batch().is_none(), "the chunk is not whole yet");
    sender.end_chunk(0);
    for (_, frame) in drain(&mut sender) {
        receiver.receive(frame).expect("received");
    }
    assert_eq!(rows(&delivered(&mut receiver)), 3000);
}

#[test]
fn a_chunk_is_taken_once_between_two_attempts() {
    let mut receiver = receiver(1);
    let batches = numbers(2000, 1000);
    let mut first = ExchangeSender::try_new(7, 0, 1, Partitioning::Gather, 1, numbers_schema(), 42)
        .expect("first");
    let mut second =
        ExchangeSender::try_new(7, 0, 2, Partitioning::Gather, 1, numbers_schema(), 42)
            .expect("second");
    first.grant(0, 1 << 30);
    second.grant(0, 1 << 30);
    // The first attempt sends half of chunk 0 and dies; the second sends chunk 0 whole; then the first's rest comes.
    first.push(0, &batches[0]).expect("pushed");
    let early = drain(&mut first);
    for (_, frame) in early {
        receiver.receive(frame).expect("received");
    }
    for batch in &batches {
        second.push(0, batch).expect("pushed");
    }
    second.end_chunk(0);
    for (_, frame) in drain(&mut second) {
        receiver.receive(frame).expect("received");
    }
    first.push(0, &batches[1]).expect("pushed");
    first.end_chunk(0);
    for (_, frame) in drain(&mut first) {
        receiver.receive(frame).expect("received late, discarded");
    }
    receiver.end_attempt(0, 1);
    assert_eq!(ints(&delivered(&mut receiver), 0), (0..2000).map(Some).collect::<Vec<_>>());
}

#[test]
fn a_gap_in_a_sequence_ends_the_statement() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver = receiver(1);
    sender.grant(0, 1 << 30);
    for batch in numbers(3000, 1000) {
        sender.push(0, &batch).expect("pushed");
    }
    let mut frames = drain(&mut sender);
    frames.remove(1);
    receiver.receive(frames.remove(0).1).expect("the first");
    let error = receiver.receive(frames.remove(0).1).expect_err("the second is missing");
    assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
}

#[test]
fn a_batch_crosses_the_frontier_as_a_copy_in_the_memory_of_the_receiver() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver = receiver(1);
    sender.grant(0, 1 << 30);
    let batch = numbers(100, 100).remove(0);
    sender.push(0, &batch).expect("pushed");
    sender.end_chunk(0);
    for (_, frame) in drain(&mut sender) {
        receiver.receive(frame).expect("received");
    }
    let out = delivered(&mut receiver);
    assert_eq!(out, vec![batch.clone()]);
    let original = batch.column(0).to_data().buffers()[0].as_ptr();
    let copy = out[0].column(0).to_data().buffers()[0].as_ptr();
    assert_ne!(original, copy, "the receiver holds its own buffers");
}
