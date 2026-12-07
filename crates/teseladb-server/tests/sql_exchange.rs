//! 025 T100 (FR-046, FR-047, FR-086, contract `exchange-frames.md`): the batches and credits of an exchange travel
//! as the port's SQL frames, with their partition; the rows of a batch are cut so that each frame fits 1 MiB and a
//! larger row goes alone (the port carries it in pieces); every frame reaches the endpoint of its statement on the
//! node, frames that come before their endpoint wait for it, and those of an ended statement are dropped.
#![cfg(target_os = "linux")]

use teseladb_io::peer::{
    KeySpan, MAX_SQL_FRAME_LEN, PeerMsg, RAFT_CHUNK_KIND, SQL_FRAMES_VERSION, SqlBatch,
    SqlBatchBody, SqlEndReason, SqlFrame, decode_frame, encode_frame_for,
};
use teseladb_server::sql_exchange::{
    Endpoint, MAX_FRAME_ROWS_BYTES, Route, Router, batch_from_wire, batch_to_wire,
    credit_from_wire, credit_to_wire,
};
use teseladb_sqlexec::exchange::{BatchFrame, CreditFrame};
use teseladb_types::{Bytes, NodeId};

/// The coordinator of [`STATEMENT`].
const COORDINATOR: NodeId = NodeId(1);
/// A statement of [`COORDINATOR`]: its node in the high 64 bits, as coordinators number them.
const STATEMENT: u128 = (1 << 64) | 0xfeed_0001;

fn rows(lengths: &[usize]) -> Vec<u8> {
    let mut out = Vec::new();
    for &len in lengths {
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend(std::iter::repeat_n(7_u8, len));
    }
    out
}

fn batch_frame(bytes: Vec<u8>) -> BatchFrame {
    BatchFrame {
        exchange: 3,
        sender: 5,
        attempt: 2,
        chunk: 11,
        seq: 4,
        last_of_chunk: true,
        last_of_sender: false,
        bytes,
    }
}

fn written(frame: SqlFrame) -> Vec<u8> {
    let mut out = Vec::new();
    encode_frame_for(&PeerMsg::Sql(frame), false, SQL_FRAMES_VERSION, &mut out).expect("encoded");
    out
}

/// The rows of a frame reach the receiver of their exchange, on the node of their sender, where the sender wrote
/// them: the port's frame takes them without a copy, and the frame read back from it has them where they are.
/// Copied into the port's frame and copied out of it again, for a receiver that only reads them, they were
/// 3.1 % of the CPU of a join of ten million rows and 5.4 % of that of a correlated subquery (025 campaign,
/// profiled pass `g3-all`).
#[test]
fn the_rows_of_a_frame_are_copied_neither_into_the_ports_frame_nor_out_of_it() {
    let frame = batch_frame(rows(&[3, 4]));
    let (written, sent) = (frame.bytes.as_ptr(), frame.bytes.clone());
    let SqlFrame::Batch(batch) = batch_to_wire(STATEMENT, 6, frame) else {
        panic!("a batch");
    };
    let (_, _, back) = batch_from_wire(batch).expect("rows");
    assert_eq!(back.bytes.as_ptr(), written, "the rows were copied on their way");
    assert_eq!(back.bytes[..], sent[..]);
}

/// The frame read back from the port's, with its rows as bytes of its own: what its sender wrote.
fn read_back(batch: SqlBatch) -> Option<(u128, u32, BatchFrame)> {
    let (statement, partition, frame) = batch_from_wire(batch)?;
    let rows = frame.bytes.to_vec();
    Some((statement, partition, frame.with_bytes(rows)))
}

#[test]
fn a_batch_and_a_credit_travel_with_their_partition_and_read_back_the_same() {
    let frame = batch_frame(rows(&[3, 4]));
    let wire = batch_to_wire(STATEMENT, 6, frame.clone());
    let bytes = written(wire.clone());
    let (msg, _) = decode_frame(&bytes).expect("decoded").expect("whole");
    let PeerMsg::Sql(SqlFrame::Batch(batch)) = msg else { panic!("a batch: {msg:?}") };
    assert_eq!(batch.partition, 6);
    assert_eq!(read_back(batch), Some((STATEMENT, 6, frame)));

    let credit = CreditFrame { attempt: 1, exchange: 3, sender: 5, bytes: 1 << 20 };
    let bytes = written(credit_to_wire(STATEMENT, 2, credit));
    let (msg, _) = decode_frame(&bytes).expect("decoded").expect("whole");
    let PeerMsg::Sql(wire) = msg else { panic!("an SQL frame") };
    assert_eq!(credit_from_wire(&wire), Some((STATEMENT, 2, credit)));
}

#[test]
fn a_frame_with_the_most_rows_a_sender_puts_in_it_fits_one_sql_frame() {
    let fill = MAX_FRAME_ROWS_BYTES - 4;
    let frame = batch_frame(rows(&[fill]));
    assert_eq!(frame.bytes.len(), MAX_FRAME_ROWS_BYTES);
    let mut frame = frame;
    frame.chunk = u32::MAX - 1;
    frame.seq = u32::MAX;
    let bytes = written(batch_to_wire(u128::MAX, u32::MAX, frame));
    assert!(bytes.len() <= MAX_SQL_FRAME_LEN, "{} bytes", bytes.len());
    assert_ne!(bytes[4], RAFT_CHUNK_KIND, "one frame, not pieces");
}

#[test]
fn a_frame_of_one_row_larger_than_a_frame_goes_in_pieces_and_reads_back_whole() {
    let frame = batch_frame(rows(&[2 * MAX_SQL_FRAME_LEN]));
    let bytes = written(batch_to_wire(STATEMENT, 0, frame.clone()));
    assert_eq!(bytes[4], RAFT_CHUNK_KIND);
    let mut at = 0;
    let mut got = None;
    while at < bytes.len() {
        let (msg, used) = decode_frame(&bytes[at..]).expect("decoded").expect("whole");
        at += used;
        got = Some(msg);
    }
    let Some(PeerMsg::Sql(SqlFrame::Batch(batch))) = got else { panic!("a batch at the end") };
    assert_eq!(read_back(batch), Some((STATEMENT, 0, frame)));
}

fn end(fragment: Option<u32>) -> SqlFrame {
    SqlFrame::End {
        statement: STATEMENT,
        fragment,
        reason: SqlEndReason::Done,
        counters: Bytes::default(),
    }
}

#[test]
fn every_frame_goes_to_the_endpoint_of_its_statement() {
    let mut router = Router::default();
    let node = NodeId(2);
    router.register(Endpoint::Receiver { statement: STATEMENT, exchange: 3, partition: 6 }, 1, 10);
    router.register(Endpoint::Sender { statement: STATEMENT, exchange: 3, sender: 5 }, 2, 20);
    router.register(Endpoint::Fragment { statement: STATEMENT, fragment: 5 }, 2, 21);
    router.register(Endpoint::Coordinator { statement: STATEMENT }, 0, 30);

    let batch = batch_to_wire(STATEMENT, 6, batch_frame(rows(&[1])));
    assert_eq!(router.route(node, batch), Route::To { shard: 1, mailbox: 10 });
    let credit =
        credit_to_wire(STATEMENT, 6, CreditFrame { attempt: 1, exchange: 3, sender: 5, bytes: 9 });
    assert_eq!(router.route(node, credit), Route::To { shard: 2, mailbox: 20 });
    let filter = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 5,
        column: "c".into(),
        filter: Bytes::default(),
    };
    assert_eq!(router.route(node, filter), Route::To { shard: 2, mailbox: 21 });
    // The end of a fragment reaches the fragment, its coordinator and the receivers of the statement here.
    assert_eq!(router.route(node, end(Some(5))), Route::Each(vec![(0, 30), (1, 10), (2, 21)]));
    assert_eq!(router.route(node, end(Some(9))), Route::Each(vec![(0, 30), (1, 10)]));
    let pieces = SqlFrame::Batch(SqlBatch {
        statement: STATEMENT,
        exchange: 0,
        sender: 5,
        partition: 0,
        attempt: 1,
        piece: 0,
        seq: 0,
        last_of_piece: false,
        last_of_sender: false,
        body: SqlBatchBody::Pieces(vec![(0, KeySpan::default())]),
    });
    assert_eq!(router.route(node, pieces), Route::To { shard: 0, mailbox: 30 });
}

#[test]
fn a_mailbox_holds_a_bounded_number_of_frames_and_bytes_and_says_it_overflowed() {
    use teseladb_server::sql_exchange::{
        MAX_MAILBOX_BYTES, MAX_MAILBOX_FRAMES, MailboxQueue, mailbox_overflow,
    };
    // Before, a mailbox grew with every frame posted to it, whatever its reader did.
    let mut queue = MailboxQueue::default();
    let credit =
        credit_to_wire(STATEMENT, 0, CreditFrame { attempt: 1, exchange: 1, sender: 4, bytes: 9 });
    for _ in 0..MAX_MAILBOX_FRAMES {
        assert!(queue.push(NodeId(3), credit.clone()));
    }
    assert!(!queue.overflowed());
    assert!(!queue.push(NodeId(3), credit.clone()), "one frame past the bound");
    assert!(queue.overflowed());
    assert_eq!(queue.held().0, MAX_MAILBOX_FRAMES);
    // Once it overflowed it takes nothing, even with room again: its reader ends the statement.
    assert!(queue.pop().is_some());
    assert!(!queue.push(NodeId(3), credit));
    let error = mailbox_overflow();
    assert_eq!(
        teseladb_sqlexec::error::code_of(&error),
        Some(teseladb_sqlexec::error::EXCEEDED_MEMORY_LIMIT)
    );
    let mut queue = MailboxQueue::default();
    let big = batch_to_wire(STATEMENT, 0, batch_frame(vec![0; 1 << 20]));
    let mut taken = 0;
    while queue.push(NodeId(3), big.clone()) {
        taken += 1;
    }
    assert!(queue.overflowed());
    assert!(queue.held().1 <= MAX_MAILBOX_BYTES);
    assert!(taken < MAX_MAILBOX_BYTES / (1 << 20), "{taken}");
    while queue.pop().is_some() {}
    assert_eq!(queue.held(), (0, 0));
}

#[test]
fn the_end_of_a_whole_statement_counts_only_from_its_coordinator() {
    use teseladb_server::sql_exchange::{coordinator_of, statement_id};
    assert_eq!(coordinator_of(STATEMENT), COORDINATOR);
    assert_eq!(statement_id(NodeId(42), 9), (42 << 64) | 9);
    assert_eq!(coordinator_of(statement_id(NodeId(42), 9)), NodeId(42));
    let mut router = Router::default();
    router.register(Endpoint::Fragment { statement: STATEMENT, fragment: 5 }, 2, 21);
    // Before, any node ended every fragment of any statement on this node and made it forget the statement.
    for other in [NodeId(2), NodeId(3), NodeId(0)] {
        assert_eq!(router.route(other, end(None)), Route::Dropped, "{other:?}");
    }
    let filter = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 5,
        column: "c".into(),
        filter: Bytes::default(),
    };
    assert_eq!(router.route(NodeId(3), filter.clone()), Route::To { shard: 2, mailbox: 21 });
    // The end of one fragment still comes from the node that runs it.
    assert_eq!(router.route(NodeId(3), end(Some(5))), Route::Each(vec![(2, 21)]));
    assert_eq!(router.route(COORDINATOR, end(None)), Route::Each(vec![(2, 21)]));
    assert_eq!(router.route(NodeId(3), filter), Route::Dropped, "the statement ended");
}

#[test]
fn a_frame_that_comes_before_its_endpoint_waits_for_it() {
    let mut router = Router::default();
    let credit =
        credit_to_wire(STATEMENT, 0, CreditFrame { attempt: 1, exchange: 1, sender: 4, bytes: 9 });
    assert_eq!(router.route(NodeId(3), credit.clone()), Route::Held);
    let released =
        router.register(Endpoint::Sender { statement: STATEMENT, exchange: 1, sender: 4 }, 1, 7);
    assert_eq!(released, vec![(NodeId(3), credit)]);
    assert_eq!(router.held_frames(), 0);
}

#[test]
fn the_frames_of_an_ended_statement_are_dropped_and_none_waits_for_it() {
    let mut router = Router::default();
    router.register(Endpoint::Coordinator { statement: STATEMENT }, 0, 1);
    let credit =
        credit_to_wire(STATEMENT, 0, CreditFrame { attempt: 1, exchange: 1, sender: 4, bytes: 9 });
    assert_eq!(router.route(NodeId(3), credit.clone()), Route::Held);
    router.forget(STATEMENT);
    assert_eq!(router.held_frames(), 0);
    assert_eq!(router.route(NodeId(3), credit), Route::Dropped);
    assert_eq!(router.route(NodeId(3), end(None)), Route::Dropped);
}

#[test]
fn an_end_that_comes_before_a_fragment_listens_tells_it_the_statement_is_over() {
    // The coordinator met its `LIMIT` while this node still opened the fragment: its end and its credit came first.
    let mut router = Router::default();
    let credit =
        credit_to_wire(STATEMENT, 0, CreditFrame { attempt: 1, exchange: 1, sender: 4, bytes: 9 });
    assert_eq!(router.route(NodeId(1), credit), Route::Held);
    assert!(!router.has_ended(STATEMENT));
    assert_eq!(router.route(NodeId(1), end(None)), Route::Each(Vec::new()));
    assert_eq!(router.held_frames(), 0, "the credit went with the statement");
    // The fragment that listens now would get no credit and no end: it learns the statement is over instead.
    let released =
        router.register(Endpoint::Sender { statement: STATEMENT, exchange: 1, sender: 4 }, 1, 7);
    assert!(released.is_empty());
    assert!(router.has_ended(STATEMENT));
    assert!(!router.has_ended(STATEMENT + 1), "another statement runs on");
}

#[test]
fn a_retry_on_the_same_node_keeps_its_route_when_the_old_attempts_inbox_goes() {
    let mut router = Router::default();
    let fragment = Endpoint::Fragment { statement: STATEMENT, fragment: 4 };
    // The first attempt listens on mailbox 7 of shard 1; the retry on the same node listens on mailbox 9.
    router.register(fragment, 1, 7);
    router.register(fragment, 1, 9);
    // The old attempt's inbox goes after the new one listens: the route stays the new attempt's.
    router.unregister(&fragment, 1, 7);
    assert_eq!(router.route(NodeId(3), end(Some(4))), Route::Each(vec![(1, 9)]));
    // The new attempt's own inbox going takes the route away.
    router.unregister(&fragment, 1, 9);
    assert_eq!(router.route(NodeId(3), end(Some(4))), Route::Held);
}

fn early_batch(statement: u128, bytes: usize) -> SqlFrame {
    SqlFrame::Batch(SqlBatch {
        statement,
        exchange: 1,
        sender: 0,
        partition: 0,
        attempt: 1,
        piece: 0,
        seq: 0,
        last_of_piece: false,
        last_of_sender: false,
        body: SqlBatchBody::Rows(Bytes::copy_from_slice(&vec![0; bytes])),
    })
}

#[test]
fn frames_of_statements_that_never_come_to_the_node_wait_within_the_nodes_bounds() {
    use teseladb_server::sql_exchange::{MAX_HELD_BYTES_ON_NODE, MAX_HELD_FRAMES_ON_NODE};
    // Before, each statement could hold 4,096 frames and nothing bounded the statements: a peer that sent frames of
    // made-up statements filled the node's memory, and they waited for ever.
    let mut router = Router::default();
    for statement in 0..(2 * MAX_HELD_FRAMES_ON_NODE as u128) {
        router.route(NodeId(3), early_batch(statement, 16));
        assert!(router.held_frames() <= MAX_HELD_FRAMES_ON_NODE);
    }
    let mut router = Router::default();
    for statement in 0..1_000_u128 {
        router.route(NodeId(3), early_batch(statement, 1 << 20));
        assert!(router.held_bytes() <= MAX_HELD_BYTES_ON_NODE, "{}", router.held_bytes());
    }
    assert!(router.dropped_frames() > 0);
}

#[test]
fn the_frames_that_wait_longest_go_first_and_a_new_statement_still_gets_its_early_frames() {
    use teseladb_server::sql_exchange::MAX_HELD_FRAMES_ON_NODE;
    let mut router = Router::default();
    for statement in 0..(MAX_HELD_FRAMES_ON_NODE as u128) {
        assert_eq!(router.route(NodeId(3), early_batch(statement, 0)), Route::Held);
    }
    let fresh = u128::MAX;
    assert_eq!(router.route(NodeId(3), early_batch(fresh, 0)), Route::Held, "room made");
    let receiver = |statement| Endpoint::Receiver { statement, exchange: 1, partition: 0 };
    assert!(router.register(receiver(0), 0, 1).is_empty(), "the oldest went");
    assert_eq!(router.register(receiver(fresh), 0, 2).len(), 1);
    assert_eq!(router.register(receiver(1), 0, 3).len(), 1, "the next oldest stays");
    assert_eq!(router.held_frames(), MAX_HELD_FRAMES_ON_NODE - 2);
    router.forget(2);
    assert_eq!(router.held_frames(), MAX_HELD_FRAMES_ON_NODE - 3);
}

#[test]
fn a_statement_holds_a_bounded_number_of_early_frames() {
    let mut router = Router::default();
    let mut held = 0;
    for sender in 0..100_000_u32 {
        let credit =
            credit_to_wire(STATEMENT, 0, CreditFrame { attempt: 1, exchange: 1, sender, bytes: 9 });
        if router.route(NodeId(3), credit) == Route::Held {
            held += 1;
        }
    }
    assert!(held < 100_000 && held == router.held_frames(), "{held}");
    assert!(router.dropped_frames() > 0);
}
