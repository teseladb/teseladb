//! 025 T099 (FR-046, FR-056, contract `exchange-frames.md`): the SQL frames 0x5A to 0x5E read
//! back as they are written, survive damaged bytes, need protocol 8 and are never written for a
//! node that speaks up to 7, are at most 1 MiB, and a batch with a row larger than a frame goes in
//! `RaftChunk` pieces of version 2, as a large `Forward` does.
#![cfg(target_os = "linux")]

use teseladb_io::peer::{
    FrameError, KeySpan, MAX_PIECE_LEN, MAX_SQL_FRAME_LEN, PeerMsg, RAFT_CHUNK_KIND,
    SQL_FRAMES_VERSION, SqlBatch, SqlBatchBody, SqlDestination, SqlEndReason, SqlFragment,
    SqlFrame, decode_frame, encode_frame_for,
};
use teseladb_keys::Hlc;
use teseladb_types::{Bytes, NodeId};

/// A statement of node 7: its coordinator's node in the high 64 bits, as coordinators number them.
const STATEMENT: u128 = (7 << 64) | 0xfedc_ba98_7654_3210;

fn span(a: &[u8], b: &[u8]) -> KeySpan {
    KeySpan { start: a.to_vec(), end: b.to_vec() }
}

fn fragment() -> SqlFrame {
    SqlFrame::Fragment(Box::new(SqlFragment {
        statement: STATEMENT,
        fragment: 3,
        attempt: 2,
        mark: Hlc { physical: 1_700_000_000_000, logical: 7 },
        deadline_ms: 1_700_000_060_000,
        user: "ana".into(),
        auth_db: "admin".into(),
        tenant: 4,
        spec: Bytes::copy_from_slice(&[5, 0, 0, 0, 0]),
        pieces: vec![span(b"a", b"m"), span(b"m", b"")],
        exchange: 2,
        outputs: vec![
            SqlDestination { node: NodeId(1), core: 0 },
            SqlDestination { node: NodeId(2), core: 3 },
        ],
    }))
}

fn batch(rows: Vec<u8>) -> SqlFrame {
    SqlFrame::Batch(SqlBatch {
        statement: STATEMENT,
        exchange: 1,
        sender: 9,
        partition: 2,
        attempt: 1,
        piece: 12,
        seq: 4,
        last_of_piece: true,
        last_of_sender: false,
        body: SqlBatchBody::Rows(Bytes::copy_from_slice(&rows)),
    })
}

fn every_frame() -> Vec<SqlFrame> {
    vec![
        fragment(),
        batch(vec![1, 2, 3, 4]),
        SqlFrame::Batch(SqlBatch {
            statement: STATEMENT,
            exchange: 0,
            sender: 0,
            partition: 0,
            attempt: 1,
            piece: 0,
            seq: 0,
            last_of_piece: false,
            last_of_sender: true,
            body: SqlBatchBody::Pieces(vec![(0, span(b"", b"k")), (1, span(b"k", b""))]),
        }),
        SqlFrame::Credit {
            statement: STATEMENT,
            exchange: 1,
            sender: 9,
            partition: 3,
            attempt: 2,
            bytes: 8 << 20,
        },
        SqlFrame::Filter {
            statement: STATEMENT,
            fragment: 3,
            column: "o_custkey".into(),
            filter: Bytes::copy_from_slice(b"bounds"),
        },
        SqlFrame::End {
            statement: STATEMENT,
            fragment: Some(3),
            reason: SqlEndReason::Done,
            counters: Bytes::copy_from_slice(b"rows=10"),
        },
        SqlFrame::End {
            statement: STATEMENT,
            fragment: None,
            reason: SqlEndReason::Cancelled,
            counters: Bytes::default(),
        },
        SqlFrame::End {
            statement: STATEMENT,
            fragment: Some(0),
            reason: SqlEndReason::Error {
                code: 50,
                message: "operation exceeded time limit".into(),
            },
            counters: Bytes::default(),
        },
    ]
}

fn written(frame: &SqlFrame, version: u16) -> Result<Vec<u8>, FrameError> {
    let mut out = Vec::new();
    encode_frame_for(&PeerMsg::Sql(frame.clone()), false, version, &mut out).map(|()| out)
}

#[test]
fn every_sql_frame_reads_back_as_written_with_its_kind() {
    let kinds: Vec<u8> = every_frame().iter().map(|f| PeerMsg::Sql(f.clone()).kind()).collect();
    assert_eq!(kinds, [0x5a, 0x5b, 0x5b, 0x5c, 0x5d, 0x5e, 0x5e, 0x5e]);
    for frame in every_frame() {
        let bytes = written(&frame, SQL_FRAMES_VERSION).expect("encode");
        let (msg, used) = decode_frame(&bytes).expect("decode").expect("whole");
        assert_eq!((msg, used), (PeerMsg::Sql(frame.clone()), bytes.len()), "{frame:?}");
        // Missing bytes ask for more.
        assert_eq!(decode_frame(&bytes[..bytes.len() - 1]), Ok(None));
    }
}

#[test]
fn damaged_sql_frames_are_refused_without_panicking() {
    for frame in every_frame() {
        let bytes = written(&frame, SQL_FRAMES_VERSION).expect("encode");
        for at in 0..bytes.len() {
            for flip in [0x01_u8, 0x80, 0xff] {
                let mut bad = bytes.clone();
                bad[at] ^= flip;
                // Any answer but a panic: more bytes, an error, or another valid frame.
                let _ = decode_frame(&bad);
            }
        }
        // A payload cut short inside the frame is malformed, never read past its end.
        let mut short = bytes.clone();
        let len = u32::from_le_bytes([short[0], short[1], short[2], short[3]]) - 1;
        short[..4].copy_from_slice(&len.to_le_bytes());
        short.pop();
        assert!(matches!(decode_frame(&short), Err(FrameError::Malformed { .. })), "{frame:?}");
    }
}

#[test]
fn sql_frames_are_not_written_for_a_node_that_speaks_up_to_7() {
    assert_eq!(SQL_FRAMES_VERSION, 8);
    const { assert!(teseladb_io::peer::PROTOCOL_VERSION >= SQL_FRAMES_VERSION) };
    for frame in every_frame() {
        let kind = PeerMsg::Sql(frame.clone()).kind();
        let mut out = vec![0xaa];
        let refused = encode_frame_for(&PeerMsg::Sql(frame), false, 7, &mut out);
        assert_eq!(refused, Err(FrameError::NeedsVersion { kind, version: SQL_FRAMES_VERSION }));
        assert_eq!(out, [0xaa], "nothing is written");
    }
}

#[test]
fn an_sql_frame_longer_than_1_mib_is_refused_from_its_header() {
    assert_eq!(MAX_SQL_FRAME_LEN, 1 << 20);
    for kind in 0x5a..=0x5e_u8 {
        let len = (MAX_SQL_FRAME_LEN as u32) - 3;
        let mut head = len.to_le_bytes().to_vec();
        head.push(kind);
        assert_eq!(decode_frame(&head), Err(FrameError::TooLarge { len: u64::from(len) }));
    }
    // A frame other than a batch does not go in pieces.
    let filter = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 1,
        column: "c".into(),
        filter: Bytes::copy_from_slice(&vec![7; MAX_SQL_FRAME_LEN]),
    };
    assert!(matches!(written(&filter, SQL_FRAMES_VERSION), Err(FrameError::TooLarge { .. })));
}

#[test]
fn a_batch_with_a_row_larger_than_a_frame_goes_in_pieces() {
    let rows: Vec<u8> = (0..3 * MAX_SQL_FRAME_LEN).map(|i| (i % 251) as u8).collect();
    let frame = batch(rows);
    let bytes = written(&frame, SQL_FRAMES_VERSION).expect("encode");
    let mut at = 0;
    let mut pieces = 0;
    while at < bytes.len() {
        let len = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4")) as usize;
        assert_eq!(bytes[at + 4], RAFT_CHUNK_KIND);
        assert!(4 + len <= MAX_PIECE_LEN);
        at += 4 + len;
        pieces += 1;
    }
    assert!(pieces >= 3, "{pieces} pieces");
    let (msg, used) = decode_frame(&bytes).expect("decode").expect("whole");
    assert_eq!((msg, used), (PeerMsg::Sql(frame), bytes.len()));
}
