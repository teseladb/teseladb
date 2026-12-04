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
fn a_sender_to_one_partition_sends_it_every_row_and_ends_every_partition() {
    let mut sender = sender(0, Partitioning::To { partition: 1 }, 3);
    let mut receivers: Vec<_> = (0..3).map(|_| receiver(1)).collect();
    for partition in 0..3 {
        sender.grant(partition, 1 << 30);
    }
    for (chunk, batch) in numbers(3000, 700).into_iter().enumerate() {
        sender.push(chunk as u32, &batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    for (partition, frame) in drain(&mut sender) {
        receivers[partition].receive(frame).expect("received");
    }
    let counts: Vec<usize> =
        receivers.iter_mut().map(|receiver| rows(&delivered(receiver))).collect();
    assert_eq!(counts, vec![0, 3000, 0]);
    assert!(receivers.iter().all(ExchangeReceiver::is_finished), "every partition got the end");
}

/// Lane R56: a local exchange (every row to the partition of its own place) sends the other partitions no frame per
/// batch, only the end of the sender; the partition it sends to gets its rows and one mark per batch.
#[test]
fn a_sender_to_one_partition_sends_the_others_only_its_end_and_no_frame_per_batch() {
    const BATCHES: usize = 6;
    let mut sender = sender(0, Partitioning::To { partition: 1 }, 3);
    let mut receivers: Vec<_> = (0..3).map(|_| receiver(1)).collect();
    for partition in 0..3 {
        sender.grant(partition, 1 << 30);
    }
    for (chunk, batch) in numbers(600, 100).into_iter().enumerate() {
        sender.push(chunk as u32, &batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    let frames = drain(&mut sender);
    let to = |partition: usize| frames.iter().filter(|(p, _)| *p == partition).count();
    assert_eq!(to(0), 1, "only the end of the sender");
    assert_eq!(to(2), 1, "only the end of the sender");
    // Each batch fits one frame: its rows, its mark, and the end of the sender.
    assert_eq!(to(1), 2 * BATCHES + 1);
    for (partition, frame) in frames {
        receivers[partition].receive(frame).expect("received");
    }
    let counts: Vec<usize> =
        receivers.iter_mut().map(|receiver| rows(&delivered(receiver))).collect();
    assert_eq!(counts, vec![0, 600, 0]);
    assert!(receivers.iter().all(ExchangeReceiver::is_finished), "every partition got the end");
}

/// Lane R56: a hash exchange marks the end of a batch only to the partitions that got rows of it; a partition that got
/// none still ends with the sender and keeps nothing of that batch.
#[test]
fn a_hash_exchange_marks_a_batch_only_where_its_rows_went() {
    let mut sender = sender(0, Partitioning::Hash { keys: vec![1] }, 4);
    let mut receivers: Vec<_> = (0..4).map(|_| receiver(1)).collect();
    for partition in 0..4 {
        sender.grant(partition, 1 << 30);
    }
    // Batches of one row: each goes to one partition.
    let batches = numbers(8, 1);
    for (chunk, batch) in batches.iter().enumerate() {
        sender.push(chunk as u32, batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    let frames = drain(&mut sender);
    let marks = frames.iter().filter(|(_, frame)| frame.bytes.is_empty()).count();
    // One mark per batch (one partition each) and one end of the sender per partition.
    assert_eq!(marks, batches.len() + 4);
    for (partition, frame) in frames {
        receivers[partition].receive(frame).expect("received");
    }
    let total: usize = receivers.iter_mut().map(|receiver| rows(&delivered(receiver))).sum();
    assert_eq!(total, 8);
    assert!(receivers.iter().all(ExchangeReceiver::is_finished));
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
    // The batch is many times the credit: what the credit lets through goes, and the rest waits for more.
    let sent: usize = drain(&mut sender).iter().map(|(_, frame)| frame.bytes.len()).sum();
    assert!(sent <= 1000, "{sent} bytes sent with a credit of 1000");
    assert!(sender.next_frame().is_none(), "a batch over the credit waits");
    assert!(!sender.wants_chunks(), "a sender with a waiting batch asks for no more chunks");
    assert!(sender.waiting_frames() >= 1);
    sender.grant(0, CREDIT);
    assert!(!drain(&mut sender).is_empty());
    assert_eq!(sender.waiting_frames(), 0);
    assert!(sender.wants_chunks());
}

/// A batch larger than the whole credit of its partition goes through it in frames, one after another as the
/// credit comes back: over the whole credit only a unit of rows alone may go, so a frame of several units larger
/// than it could never leave, and its sender waited for ever (the simulator's `sql_exchange` workload, whose
/// receivers grant 512 bytes, found it).
#[test]
fn a_batch_over_the_whole_credit_of_its_partition_goes_through_it_in_frames() {
    const SMALL: u64 = 512;
    let mut sender = sender(0, Partitioning::Gather, 1);
    let mut receiver =
        ExchangeReceiver::try_new(7, 1, SMALL, numbers_schema()).expect("a receiver");
    sender.grant(0, receiver.initial_credit());
    sender.push(0, &numbers(2_000, 2_000)[0]).expect("pushed");
    sender.end_chunk(0);
    sender.finish();
    let mut frames_sent = 0;
    loop {
        let frames = drain(&mut sender);
        if frames.is_empty() {
            break;
        }
        for (_, frame) in frames {
            frames_sent += 1;
            receiver.receive(frame).expect("a frame its credit lets through");
            for credit in receiver.credits() {
                sender.grant(0, credit.bytes.into());
            }
        }
    }
    assert_eq!(sender.waiting_frames(), 0, "frames no credit will ever let through");
    assert!(frames_sent > 2, "{frames_sent} frames for a batch many times the credit");
    assert_eq!(ints(&delivered(&mut receiver), 0), (0..2_000).map(Some).collect::<Vec<_>>());
    assert!(receiver.is_finished());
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
    // A batch of several units of rows: one unit alone over the whole credit is taken, as a row alone was.
    sender.push(0, &numbers(100_000, 100_000)[0]).expect("pushed");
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
fn each_attempt_has_its_own_credit_and_a_replaced_attempt_gives_none_back() {
    let mut receiver =
        ExchangeReceiver::try_new(7, 1, 20_000, numbers_schema()).expect("a receiver");
    let mut first = ExchangeSender::try_new(7, 0, 1, Partitioning::Gather, 1, numbers_schema(), 42)
        .expect("a sender");
    first.grant(0, receiver.initial_credit());
    let batches = numbers(500, 100);
    first.push(0, &batches[0]).expect("pushed");
    first.push(0, &batches[1]).expect("pushed");
    let mut early = drain(&mut first).into_iter();
    receiver.receive(early.next().expect("a frame").1).expect("received");
    let grant = receiver.next_attempt(0);
    assert_eq!((grant.sender, grant.attempt, u64::from(grant.bytes)), (0, 2, 20_000));
    assert!(receiver.credits().is_empty(), "the replaced attempt gets none back");
    let mut second =
        ExchangeSender::try_new(7, 0, 2, Partitioning::Gather, 1, numbers_schema(), 42)
            .expect("a sender");
    second.grant(0, grant.bytes.into());
    for batch in &batches {
        second.push(0, batch).expect("pushed");
    }
    second.end_chunk(0);
    second.finish();
    loop {
        let frames = drain(&mut second);
        if frames.is_empty() {
            break;
        }
        for (_, frame) in frames {
            receiver.receive(frame).expect("within the credit of attempt 2");
            for credit in receiver.credits() {
                assert_eq!(credit.attempt, 2);
                second.grant(0, credit.bytes.into());
            }
        }
    }
    for (_, late) in early {
        receiver.receive(late).expect("a late frame of attempt 1 is dropped");
    }
    assert_eq!(ints(&delivered(&mut receiver), 0), (0..500).map(Some).collect::<Vec<_>>());
    assert!(receiver.is_finished());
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

/// A batch of one text column whose rows have the lengths of `lengths`.
fn texts(lengths: &[usize]) -> RecordBatch {
    use std::rc::Rc;
    use teseladb_columns::array::{ArrayRef, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    let schema = Rc::new(Schema::new(vec![Field::new("t", DataType::Utf8, false)]));
    let column: ArrayRef =
        Rc::new(StringArray::from_iter_values(lengths.iter().map(|&len| "x".repeat(len))));
    RecordBatch::try_new(schema, vec![column]).expect("a batch")
}

fn texts_sender(max_frame: usize) -> ExchangeSender {
    let schema = texts(&[]).schema();
    let mut sender =
        ExchangeSender::try_new(7, 0, 1, Partitioning::Gather, 1, schema, 42).expect("a sender");
    sender.set_max_frame_bytes(max_frame);
    sender
}

#[test]
fn a_batch_larger_than_a_frame_goes_in_frames_of_whole_rows_that_each_fit() {
    let mut sender = texts_sender(10_000);
    let schema = texts(&[]).schema();
    let mut receiver = ExchangeReceiver::try_new(7, 1, 1 << 30, schema).expect("a receiver");
    sender.grant(0, 1 << 30);
    let batch = texts(&vec![100; 1000]);
    sender.push(0, &batch).expect("pushed");
    sender.end_chunk(0);
    sender.finish();
    let frames = drain(&mut sender);
    let with_rows: Vec<_> = frames.iter().filter(|(_, frame)| !frame.bytes.is_empty()).collect();
    assert!(with_rows.len() >= 10, "{} frames", with_rows.len());
    for (_, frame) in &with_rows {
        assert!(frame.bytes.len() <= 10_000, "a frame of {} bytes", frame.bytes.len());
    }
    let seqs: Vec<u32> = frames.iter().filter(|(_, f)| f.chunk == 0).map(|(_, f)| f.seq).collect();
    assert_eq!(seqs, (0..seqs.len() as u32).collect::<Vec<_>>(), "consecutive within the chunk");
    for (_, frame) in frames {
        receiver.receive(frame).expect("received");
    }
    let out = delivered(&mut receiver);
    assert_eq!(concat(&out), batch, "every row once, in order");
    assert!(receiver.is_finished());
}

#[test]
fn a_row_larger_than_a_frame_goes_alone_in_its_own_frame() {
    let mut sender = texts_sender(10_000);
    sender.grant(0, 1 << 30);
    sender.push(0, &texts(&[10, 50_000, 10])).expect("pushed");
    let frames = drain(&mut sender);
    let sizes: Vec<usize> = frames.iter().map(|(_, frame)| frame.bytes.len()).collect();
    assert_eq!(sizes.len(), 3, "{sizes:?}");
    assert!(sizes[1] > 50_000, "the large row alone: {sizes:?}");
}

#[test]
fn a_row_larger_than_the_whole_credit_goes_once_the_sender_holds_all_its_credit() {
    let schema = texts(&[]).schema();
    let mut sender = texts_sender(10_000);
    let mut receiver = ExchangeReceiver::try_new(7, 1, 20_000, schema).expect("a receiver");
    sender.grant(0, receiver.initial_credit());
    sender.push(0, &texts(&[1000])).expect("pushed");
    sender.push(0, &texts(&[50_000])).expect("pushed");
    let (_, small) = sender.next_frame().expect("the small row fits its credit");
    assert!(sender.next_frame().is_none(), "the large row waits while bytes are in flight");
    receiver.receive(small).expect("received");
    for credit in receiver.credits() {
        sender.grant(0, credit.bytes.into());
    }
    let (_, large) = sender.next_frame().expect("the whole credit is back: the large row goes");
    receiver.receive(large).expect("a row over the credit sent with the whole credit is kept");
    assert!(sender.next_frame().is_none());
    let credits = receiver.credits();
    assert_eq!(credits.iter().map(|c| u64::from(c.bytes)).sum::<u64>(), 20_000);
}

#[test]
fn a_row_larger_than_the_credit_sent_while_bytes_are_in_flight_ends_the_statement() {
    let schema = texts(&[]).schema();
    let mut sender = texts_sender(10_000);
    let mut receiver = ExchangeReceiver::try_new(7, 1, 20_000, schema).expect("a receiver");
    sender.grant(0, 1 << 30);
    sender.push(0, &texts(&[1000])).expect("pushed");
    sender.push(0, &texts(&[50_000])).expect("pushed");
    let frames = drain(&mut sender);
    let mut frames = frames.into_iter();
    receiver.receive(frames.next().expect("small").1).expect("received");
    let error = receiver.receive(frames.next().expect("large").1).expect_err("over the credit");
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

#[test]
fn a_receiver_takes_the_senders_numbered_from_its_first_and_refuses_the_others() {
    let mut receiver = ExchangeReceiver::try_new(7, 2, CREDIT, numbers_schema())
        .expect("a receiver")
        .with_first_sender(5);
    let end = |sender| BatchFrame {
        exchange: 7,
        sender,
        attempt: 1,
        chunk: teseladb_sqlexec::exchange::END_OF_SENDER,
        seq: 0,
        last_of_chunk: true,
        last_of_sender: true,
        bytes: Vec::new(),
    };
    let refused = receiver.receive(end(0)).expect_err("sender 0 is not one of its senders");
    assert_eq!(code_of(&refused), Some(INTERNAL_ERROR));
    assert!(receiver.receive(end(7)).is_err());
    receiver.receive(end(5)).expect("sender 5");
    assert!(!receiver.is_finished());
    receiver.receive(end(6)).expect("sender 6");
    assert!(receiver.is_finished());
}

/// Two senders of the same exchange, one that pushes batches and one that queues the rows another sender encoded
/// on another thread (025 FR-045: a piece read away from its fragment), send the same frames.
#[test]
fn rows_encoded_by_another_sender_of_the_exchange_go_out_as_the_rows_of_a_pushed_batch() {
    for (partitioning, partitions) in [
        (Partitioning::Hash { keys: vec![1] }, 4),
        (Partitioning::Broadcast, 3),
        (Partitioning::Gather, 1),
    ] {
        let mut pushed = sender(0, partitioning.clone(), partitions);
        let mut queued = sender(0, partitioning.clone(), partitions);
        // The encoder of the thread that read the piece: no exchange, sender or attempt of its own.
        let encoder =
            ExchangeSender::try_new(0, 0, 0, partitioning, partitions, numbers_schema(), 42)
                .expect("an encoder");
        for partition in 0..partitions {
            pushed.grant(partition, CREDIT);
            queued.grant(partition, CREDIT);
        }
        for (chunk, batch) in numbers(3_000, 1000).into_iter().enumerate() {
            pushed.push(chunk as u32, &batch).expect("pushed");
            for (partition, bytes) in encoder.encode(&batch).expect("encoded") {
                queued.push_rows(chunk as u32, partition, bytes);
            }
            pushed.end_chunk(chunk as u32);
            queued.end_chunk(chunk as u32);
        }
        pushed.finish();
        queued.finish();
        assert_eq!(drain(&mut queued), drain(&mut pushed));
    }
}

#[test]
fn rows_for_a_partition_the_sender_does_not_have_or_without_bytes_are_dropped() {
    let mut sender = sender(0, Partitioning::Hash { keys: vec![1] }, 2);
    let encoder = ExchangeSender::try_new(
        0,
        0,
        0,
        Partitioning::Hash { keys: vec![1] },
        2,
        numbers_schema(),
        42,
    )
    .expect("an encoder");
    for partition in 0..2 {
        sender.grant(partition, CREDIT);
    }
    let batch = numbers(100, 100).remove(0);
    let (_, bytes) = encoder.encode(&batch).expect("encoded").into_iter().next().expect("rows");
    sender.push_rows(0, 2, bytes);
    sender.push_rows(0, 0, Vec::new());
    assert_eq!(sender.waiting_frames(), 0);
    assert!(sender.next_frame().is_none(), "nothing was queued");
}

#[test]
fn a_frame_over_the_credit_left_but_within_the_whole_credit_waits_for_credit_back() {
    let schema = texts(&[]).schema();
    let mut sender = texts_sender(30_000);
    let mut receiver = ExchangeReceiver::try_new(7, 1, 20_000, schema).expect("a receiver");
    sender.grant(0, receiver.initial_credit());
    sender.push(0, &texts(&[5_000])).expect("pushed");
    sender.push(0, &texts(&[18_000])).expect("pushed");
    let (_, first) = sender.next_frame().expect("the first row fits its credit");
    assert!(sender.next_frame().is_none(), "the second fits the whole credit, not what is left");
    receiver.receive(first).expect("received");
    for credit in receiver.credits() {
        sender.grant(0, credit.bytes.into());
    }
    let (_, second) = sender.next_frame().expect("the credit is back");
    receiver.receive(second).expect("within the credit");
}

/// The first frame a sender of `attempt` sends with a credit far above the receiver's.
fn frame_of_attempt(attempt: u8) -> BatchFrame {
    let mut sender =
        ExchangeSender::try_new(7, 0, attempt, Partitioning::Gather, 1, numbers_schema(), 42)
            .expect("a sender");
    sender.grant(0, 1 << 30);
    sender.push(0, &numbers(1000, 1000)[0]).expect("pushed");
    sender.next_frame().expect("a frame").1
}

#[test]
fn a_frame_of_an_attempt_the_coordinator_never_runs_ends_the_statement() {
    use teseladb_sqlexec::exchange::MAX_ATTEMPTS;
    for attempt in [0, MAX_ATTEMPTS + 1, u8::MAX] {
        let mut receiver = receiver(1);
        let error = receiver.receive(frame_of_attempt(attempt)).expect_err("attempt out of range");
        assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "attempt {attempt}: {error}");
    }
    for attempt in 1..=MAX_ATTEMPTS {
        receiver(1).receive(frame_of_attempt(attempt)).expect("an attempt the coordinator runs");
    }
}

#[test]
fn a_sender_cannot_pass_its_credit_by_naming_new_attempts() {
    // Before, every attempt number a frame named opened a ledger with the whole credit: a hostile sender that
    // ignored its credit sent 255 times the credit before the receiver said a word.
    let one = frame_of_attempt(1).bytes.len() as u64;
    let mut receiver = ExchangeReceiver::try_new(7, 1, one, numbers_schema()).expect("a receiver");
    let mut refused = None;
    for attempt in 1..=u8::MAX {
        if let Err(error) = receiver.receive(frame_of_attempt(attempt)) {
            refused = Some(attempt);
            assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
            break;
        }
    }
    let used = refused.expect("the receiver refuses an attempt");
    assert!(used <= teseladb_sqlexec::exchange::MAX_ATTEMPTS + 1, "refused only at attempt {used}");
}

/// The frames of a sender of one chunk of 2,000 rows in two batches, its end and the sender's end.
fn one_chunk_and_end() -> Vec<BatchFrame> {
    let mut sender = sender(0, Partitioning::Gather, 1);
    sender.grant(0, 1 << 30);
    for batch in numbers(2000, 1000) {
        sender.push(0, &batch).expect("pushed");
    }
    sender.end_chunk(0);
    sender.finish();
    drain(&mut sender).into_iter().map(|(_, frame)| frame).collect()
}

#[test]
fn a_sender_that_ends_with_a_chunk_not_whole_ends_the_statement() {
    // The frame that closes chunk 0 is lost: before, the receiver took the sender's end, said it was finished and the
    // rows of the chunk were missing without an error.
    let mut frames = one_chunk_and_end();
    let closing = frames.iter().position(|frame| frame.last_of_chunk).expect("the chunk's mark");
    frames.remove(closing);
    let mut receiver = receiver(1);
    let mut outcome = Ok(());
    for frame in frames {
        outcome = receiver.receive(frame);
        if outcome.is_err() {
            break;
        }
    }
    let error = outcome.expect_err("the end of a sender with a chunk half sent");
    assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
    assert!(!receiver.is_finished());
}

#[test]
fn a_frame_after_its_senders_end_ends_the_statement() {
    let frames = one_chunk_and_end();
    let mut receiver = receiver(1);
    for frame in frames.iter().cloned() {
        receiver.receive(frame).expect("received");
    }
    // A receiver is finished once its senders ended and the rows it holds were taken.
    assert!(!delivered(&mut receiver).is_empty(), "the chunk's rows");
    assert!(receiver.is_finished());
    for again in [frames.last().cloned().expect("the end"), frames[0].clone()] {
        let error = receiver.receive(again).expect_err("a frame after the end");
        assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
    }
}

#[test]
fn credit_granted_past_the_largest_number_saturates_and_a_grant_to_no_partition_is_ignored() {
    let mut sender = sender(0, Partitioning::Gather, 1);
    sender.grant(0, u64::MAX);
    sender.grant(0, u64::MAX);
    sender.grant(1, u64::MAX);
    sender.grant(usize::MAX, 1);
    sender.push(0, &numbers(1000, 1000)[0]).expect("pushed");
    assert!(sender.next_frame().is_some(), "the saturated credit lets the frame go");
}

#[test]
fn rows_of_a_frame_that_are_not_rows_of_its_schema_end_the_statement_without_a_fault() {
    // Before, the receiver handed another node's bytes to the row decoders, which index them as well formed: a row
    // cut short stopped the node (panics abort it) instead of failing the statement.
    let good = frame_of_attempt(1);
    let first_row_len =
        u32::from_le_bytes([good.bytes[0], good.bytes[1], good.bytes[2], good.bytes[3]]) as usize;
    let mut hostile: Vec<Vec<u8>> = vec![
        vec![1, 2, 3],
        vec![4, 0, 0, 0, 1, 2, 3, 4],
        vec![0xff, 0xff, 0xff, 0x7f, 1],
        good.bytes[..4 + first_row_len - 1].to_vec(),
    ];
    // The first row with its text's sentinel saying a block holds more than a block.
    let mut long_block = good.bytes[..4 + first_row_len].to_vec();
    let text_at = 4 + 9 + 9;
    long_block[text_at] = 2;
    long_block.truncate(text_at + 1);
    long_block.extend_from_slice(&[b'1'; 8]);
    long_block.push(200);
    let len = u32::try_from(long_block.len() - 4).expect("small");
    long_block[..4].copy_from_slice(&len.to_le_bytes());
    hostile.push(long_block);
    for bytes in hostile {
        let frame = BatchFrame { bytes: bytes.clone(), ..good.clone() };
        let error = receiver(1).receive(frame).expect_err("not rows");
        assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{bytes:?}: {error}");
    }
    receiver(1).receive(good).expect("the rows a sender writes");
}

/// A frame without rows of `chunk`, first of its chunk, that closes it or not.
fn empty_frame(chunk: u32, last_of_chunk: bool) -> BatchFrame {
    BatchFrame {
        exchange: 7,
        sender: 0,
        attempt: 1,
        chunk,
        seq: 0,
        last_of_chunk,
        last_of_sender: false,
        bytes: Vec::new(),
    }
}

#[test]
fn frames_without_rows_do_not_grow_the_table_of_chunks() {
    use teseladb_sqlexec::exchange::MAX_EMPTY_OPENINGS;
    // Before, each frame without rows of a new chunk kept an entry: they cost no credit, so a sender grew the table
    // without bound.
    let mut marks = receiver(1);
    for chunk in 0..200_000 {
        marks.receive(empty_frame(chunk, true)).expect("a chunk with no row here");
    }
    assert_eq!(marks.chunks_held(), 0, "a chunk with no row keeps nothing");
    let mut openings = receiver(1);
    let mut refused = None;
    for chunk in 0..(MAX_EMPTY_OPENINGS + 10) {
        if let Err(error) = openings.receive(empty_frame(chunk, false)) {
            assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
            refused = Some(chunk);
            break;
        }
    }
    assert_eq!(refused, Some(MAX_EMPTY_OPENINGS));
    assert!(openings.chunks_held() <= MAX_EMPTY_OPENINGS as usize);
}

#[test]
fn a_hash_exchange_whose_partitions_get_no_row_of_most_chunks_keeps_only_the_chunks_with_rows() {
    let mut sender = sender(0, Partitioning::Hash { keys: vec![1] }, 8);
    let mut receivers: Vec<_> = (0..8).map(|_| receiver(1)).collect();
    for partition in 0..8 {
        sender.grant(partition, 1 << 30);
    }
    // One row per chunk: seven partitions of eight get only its mark.
    for (chunk, batch) in numbers(300, 1).into_iter().enumerate() {
        sender.push(chunk as u32, &batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    for (partition, frame) in drain(&mut sender) {
        receivers[partition].receive(frame).expect("received");
    }
    let mut all = Vec::new();
    let mut held = 0;
    for receiver in &mut receivers {
        held += receiver.chunks_held();
        all.extend(ints(&delivered(receiver), 0));
        assert!(receiver.is_finished());
    }
    all.sort();
    assert_eq!(all, (0..300).map(Some).collect::<Vec<_>>());
    assert_eq!(held, 300, "one chunk kept per row, not one per partition");
}

#[test]
fn a_mark_of_the_end_of_chunks_that_does_not_end_its_sender_ends_the_statement() {
    let mut end = one_chunk_and_end().pop().expect("the end");
    end.last_of_sender = false;
    let error = receiver(1).receive(end).expect_err("an end that is not one");
    assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");
}

/// What `batches`, one chunk each, give each of `partitions` receivers through a sender of `partitioning`.
fn spread_values(
    partitioning: Partitioning,
    partitions: usize,
    batches: &[RecordBatch],
) -> Vec<Vec<Option<i64>>> {
    let schema = batches[0].schema();
    let mut sender =
        ExchangeSender::try_new(7, 0, 1, partitioning, partitions, std::rc::Rc::clone(&schema), 42)
            .expect("a sender");
    let mut receivers: Vec<_> = (0..partitions)
        .map(|_| {
            ExchangeReceiver::try_new(7, 1, CREDIT, std::rc::Rc::clone(&schema)).expect("receiver")
        })
        .collect();
    for partition in 0..partitions {
        sender.grant(partition, CREDIT);
    }
    for (chunk, batch) in batches.iter().enumerate() {
        sender.push(chunk as u32, batch).expect("pushed");
        sender.end_chunk(chunk as u32);
    }
    sender.finish();
    for (partition, frame) in drain(&mut sender) {
        receivers[partition].receive(frame).expect("received");
    }
    receivers
        .iter_mut()
        .map(|receiver| {
            let values = ints(&delivered(receiver), 0);
            assert!(receiver.is_finished());
            values
        })
        .collect()
}

#[test]
fn a_null_aware_hash_exchange_sends_null_keys_and_each_batchs_first_row_to_every_partition() {
    // The build side of `NOT IN` spread by key: every partition must see a null key when the side has one, and some
    // row when the side has one; every other row goes where a hash exchange sends it, once.
    use std::rc::Rc;
    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    let schema = Rc::new(Schema::new(vec![Field::new("v", DataType::Int64, true)]));
    let values: Vec<Option<i64>> =
        (0..100).map(|v| if v % 10 == 3 { None } else { Some(v) }).collect();
    let batch = |part: &[Option<i64>]| {
        let column: ArrayRef = Rc::new(Int64Array::from(part.to_vec()));
        RecordBatch::try_new(Rc::clone(&schema), vec![column]).expect("a batch")
    };
    let batches = [batch(&values[..50]), batch(&values[50..])];
    let partitions = 4;
    let aware = spread_values(Partitioning::HashNullAware { keys: vec![0] }, partitions, &batches);
    let plain = spread_values(Partitioning::Hash { keys: vec![0] }, partitions, &batches);
    let firsts = [values[0], values[50]];
    for (partition, got) in aware.iter().enumerate() {
        assert_eq!(got.iter().filter(|v| v.is_none()).count(), 10, "partition {partition}");
        for first in firsts {
            assert!(got.contains(&first), "partition {partition} lacks the first row {first:?}");
        }
        // Past the null keys and the first rows, a partition gets what the hash gives it, each row once.
        let mut rest: Vec<Option<i64>> =
            got.iter().copied().filter(|v| v.is_some() && !firsts.contains(v)).collect();
        let mut want: Vec<Option<i64>> = plain[partition]
            .iter()
            .copied()
            .filter(|v| v.is_some() && !firsts.contains(v))
            .collect();
        rest.sort();
        want.sort();
        assert_eq!(rest, want, "partition {partition}");
    }
    // An empty side sends no row anywhere.
    let none =
        spread_values(Partitioning::HashNullAware { keys: vec![0] }, partitions, &[batch(&[])]);
    assert!(none.iter().all(Vec::is_empty));
}
