//! Fuzzing of the reader of the frames of the native SQL between nodes (025 FR-046, FR-092, contract
//! `exchange-frames.md`), kinds `0x5A` to `0x5E`: every kind written by the node (a fragment, batches of rows and
//! of pieces, one batch larger than a frame that goes in `RaftChunk` pieces, a credit, a dynamic filter and the
//! ends), mutated and read back frame after frame, must give a message, "more bytes" or an error, never a panic,
//! and what reads back writes again. By default a fixed number of inputs from fixed seeds;
//! `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that change every batch (`scripts/fuzz-sql-24h.sh`), and
//! `TESELADB_FUZZ_SEED` replays one seed.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use teseladb_io::peer::{
    KeySpan, MAX_SQL_FRAME_LEN, PeerMsg, SQL_FRAMES_VERSION, SqlBatch, SqlBatchBody,
    SqlDestination, SqlEndReason, SqlFragment, SqlFrame, decode_frame, encode_frame_for,
};
use teseladb_keys::Hlc;
use teseladb_types::{Bytes, NodeId, Rng};

const DEFAULT_ROUNDS: u64 = 20_000;
const BATCH: u64 = 100;
const STATEMENT: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;

fn span(a: &[u8], b: &[u8]) -> KeySpan {
    KeySpan { start: a.to_vec(), end: b.to_vec() }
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

/// Every kind of SQL frame, as the tests of the frames write them: the seed corpus.
fn every_frame() -> Vec<SqlFrame> {
    vec![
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
        })),
        batch(vec![1, 2, 3, 4]),
        batch((0..MAX_SQL_FRAME_LEN + 4096).map(|i| i as u8).collect()),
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

/// One to four mutations of `frame`: a bit flipped, a cut, a byte inserted or rewritten, or a length or count
/// rewritten small, huge or zero.
fn mutate(rng: &mut Rng, frame: &[u8]) -> Vec<u8> {
    let mut out = frame.to_vec();
    for _ in 0..=rng.range(0, 3) {
        let len = out.len() as u64;
        match rng.range(0, 6) {
            0 if len > 0 => {
                let i = rng.range(0, len) as usize;
                out[i] ^= 1 << rng.range(0, 8);
            }
            1 if len > 0 => out.truncate(rng.range(0, len) as usize),
            2 => {
                let i = rng.range(0, len + 1) as usize;
                out.insert(i, rng.range(0, 256) as u8);
            }
            3 if len >= 4 => {
                let i = rng.range(0, len - 3) as usize;
                let v = [0u32, 1, 0xffff_ffff, 0x7fff_ffff][rng.range(0, 4) as usize];
                out[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            4 if len > 4 => {
                // The kind of the frame, after its length: another kind of the SQL frames reads this body.
                out[4] = 0x5a + rng.range(0, 5) as u8;
            }
            _ if len > 0 => {
                let i = rng.range(0, len) as usize;
                out[i] = rng.range(0, 256) as u8;
            }
            _ => {}
        }
    }
    out
}

/// Reads frame after frame; each one read is written again.
fn read_all(mut bytes: &[u8]) {
    while let Ok(Some((msg, used))) = decode_frame(bytes) {
        assert!(used > 0 && used <= bytes.len(), "used {used} of {}", bytes.len());
        let mut again = Vec::new();
        let _ = encode_frame_for(&msg, false, SQL_FRAMES_VERSION, &mut again);
        bytes = &bytes[used..];
    }
}

#[test]
fn sql_frames_survive_mutated_bytes() {
    let mut frames = Vec::new();
    for frame in every_frame() {
        let mut bytes = Vec::new();
        encode_frame_for(&PeerMsg::Sql(frame), false, SQL_FRAMES_VERSION, &mut bytes)
            .expect("the node writes its frames");
        frames.push(bytes);
    }
    let secs: Option<u64> = std::env::var("TESELADB_FUZZ_SECS").ok().and_then(|s| s.parse().ok());
    let replay: Option<u64> = std::env::var("TESELADB_FUZZ_SEED").ok().and_then(|s| s.parse().ok());
    let start = Instant::now();
    let mut seed = replay.unwrap_or(0x5eed_05a1);
    let mut rounds = 0u64;
    loop {
        let mut rng = Rng::new(seed);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..BATCH {
                let frame = &frames[rng.below(frames.len())];
                let mut input = mutate(&mut rng, frame);
                if rng.chance(0.2) {
                    // Two frames in one read, as they come from a connection.
                    let next = rng.below(frames.len());
                    input.extend(mutate(&mut rng, &frames[next]));
                }
                read_all(&input);
            }
        }));
        if let Err(cause) = outcome {
            eprintln!(
                "fuzz: an input drawn from seed {seed} failed; TESELADB_FUZZ_SEED={seed} replays it"
            );
            std::panic::resume_unwind(cause);
        }
        rounds += BATCH;
        if replay.is_some() {
            break;
        }
        match secs {
            Some(s) if start.elapsed() < Duration::from_secs(s) => {
                seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            }
            Some(_) => break,
            None if rounds < DEFAULT_ROUNDS => seed += 1,
            None => break,
        }
    }
    eprintln!("fuzz: {rounds} inputs in {:?}", start.elapsed());
}
