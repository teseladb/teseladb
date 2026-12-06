//! Fuzzing of the reader of the inference frames between nodes (026 FR-083, FR-113, SC-021; 007 `peer-frames.md`),
//! kind `0x5F`: requests and answers generated with any texts, vectors, reasons and refusals, written as a node writes
//! them for protocol 11, read back as they were written and then damaged; random bodies under an inference header; and
//! headers that declare more than the 4 MiB of an inference frame. A reading gives a frame, "more bytes" or an error,
//! never a panic; a frame read holds at most a bound of its input's bytes in its lists and texts, capacities included
//! (a count or a length is never reserved before its bytes arrived); a header over the cap is refused from its first
//! five bytes; and every frame read writes again and reads back the same, with its reasons cut as a node writes them.
//!
//! The engine's allocator is the global allocator of every program that links teseladb-io, so the counting allocator
//! of the other fuzzing targets (`teseladb_sqltest::peak_allocator!`) cannot be installed here: the bound is checked on
//! what the frame read holds.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-infer-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

#![cfg(target_os = "linux")]

use std::time::Instant;

use teseladb_io::peer::{
    FrameError, INFER_FRAMES_VERSION, INFER_KIND, InferFrame, InferMode, InferRefusal, InferReply,
    InferRequest, InferResponse, InferText, MAX_INFER_FRAME_LEN, PeerMsg, REASON_MAX, decode_frame,
    encode_frame_for,
};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = 5_000;
/// Bytes a frame read may hold for each byte of its input: an empty text of a request is one byte that reads as a
/// `String` of 24, in a list that doubles as it grows.
const PER_BYTE: usize = 64;
/// Bytes a reading may hold whatever its input.
const SLACK: usize = 4 << 10;
/// Bytes of a frame's header: its length, kind, flags and two spare bytes.
const HEADER: usize = 8;
/// The largest `len` field of an inference frame: it counts what follows itself.
const MAX_LEN_FIELD: usize = MAX_INFER_FRAME_LEN - 4;
/// Pieces the generated texts and reasons are made of: ASCII, two-, three- and four-byte characters.
const PIECES: [&str; 8] = ["a", "gato", " ", "ñ", "é", "猫", "𝄞", "\u{0}"];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn text(rng: &mut StdRng, most: usize) -> String {
    let pieces = rng.random_range(0..=most);
    (0..pieces).map(|_| *fuzz::pick(rng, &PIECES)).collect()
}

fn request(rng: &mut StdRng) -> InferRequest {
    let most = *fuzz::pick(rng, &[0usize, 4, 64, 1000]);
    let length = *fuzz::pick(rng, &[4usize, 40, 400]);
    let mut sha256 = [0u8; 32];
    rng.fill_bytes(&mut sha256);
    let any: u32 = rng.random();
    InferRequest {
        req: rng.random(),
        model: text(rng, 20),
        version: rng.random(),
        sha256,
        mode: if rng.random_bool(0.5) { InferMode::Query } else { InferMode::Document },
        dimensions: *fuzz::pick(rng, &[0u32, 384, 1024, any]),
        texts: (0..rng.random_range(0..=most)).map(|_| text(rng, length)).collect(),
    }
}

fn answer(rng: &mut StdRng) -> InferResponse {
    let reply = match rng.random_range(0..4u8) {
        0 => InferReply::Refused(InferRefusal::NoModel),
        1 => InferReply::Refused(InferRefusal::Busy),
        _ => {
            let most = *fuzz::pick(rng, &[0usize, 4, 64]);
            let dims = *fuzz::pick(rng, &[0usize, 3, 384, 1024]);
            let texts = (0..rng.random_range(0..=most))
                .map(|_| InferText {
                    index: rng.random(),
                    tokens: rng.random(),
                    truncated: rng.random_bool(0.5),
                    result: if rng.random_bool(0.8) {
                        // Any bits: values that are not numbers too.
                        Ok((0..dims).map(|_| f32::from_bits(rng.random())).collect())
                    } else {
                        Err(text(rng, REASON_MAX / 4))
                    },
                })
                .collect();
            InferReply::Texts(texts)
        }
    };
    InferResponse { req: rng.random(), reply }
}

fn frame(rng: &mut StdRng) -> InferFrame {
    if rng.random_bool(0.5) {
        InferFrame::Request(request(rng))
    } else {
        InferFrame::Response(answer(rng))
    }
}

fn write(f: InferFrame) -> Result<Vec<u8>, FrameError> {
    let mut bytes = Vec::new();
    encode_frame_for(&PeerMsg::Infer(f), false, INFER_FRAMES_VERSION, &mut bytes).map(|()| bytes)
}

/// `reason` cut to [`REASON_MAX`] bytes at a character's boundary, as a node writes it.
fn cut(reason: &str) -> String {
    let mut end = reason.len().min(REASON_MAX);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

/// `f` as it reads back once written: its reasons cut.
fn as_written(f: &InferFrame) -> InferFrame {
    match f {
        InferFrame::Response(InferResponse { req, reply: InferReply::Texts(texts) }) => {
            let texts = texts
                .iter()
                .map(|t| InferText {
                    result: t.result.clone().map_err(|why| cut(&why)),
                    ..t.clone()
                })
                .collect();
            InferFrame::Response(InferResponse { req: *req, reply: InferReply::Texts(texts) })
        }
        other => other.clone(),
    }
}

/// The `len` field and kind of the header at the start of `bytes`, when they arrived.
fn header(bytes: &[u8]) -> Option<(usize, u8)> {
    let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    Some((len, *bytes.get(4)?))
}

/// The bytes `f` holds in its lists and texts, with their capacities.
fn held(f: &InferFrame) -> usize {
    match f {
        InferFrame::Request(r) => {
            r.model.capacity()
                + r.texts.capacity() * size_of::<String>()
                + r.texts.iter().map(String::capacity).sum::<usize>()
        }
        InferFrame::Response(InferResponse { reply: InferReply::Texts(texts), .. }) => {
            texts.capacity() * size_of::<InferText>()
                + texts
                    .iter()
                    .map(|t| match &t.result {
                        Ok(v) => v.capacity() * size_of::<f32>(),
                        Err(why) => why.capacity(),
                    })
                    .sum::<usize>()
        }
        InferFrame::Response(_) => 0,
    }
}

/// One reading of `bytes`: what a frame read holds is bounded by their length, an inference header over the cap is
/// refused, and an inference frame read writes again and reads back the same.
fn read(bytes: &[u8]) -> Option<usize> {
    let read = decode_frame(bytes);
    if let Ok(Some((PeerMsg::Infer(f), _))) = &read {
        assert_bounded(held(f), bytes.len(), PER_BYTE, SLACK, "an inference frame");
    }
    if let Some((len, INFER_KIND)) = header(bytes)
        && len > MAX_LEN_FIELD
    {
        assert!(matches!(read, Err(FrameError::TooLarge { .. })), "{len} bytes declared: {read:?}");
    }
    let (msg, used) = read.ok().flatten()?;
    assert!(used > 0 && used <= bytes.len(), "used {used} of {}", bytes.len());
    if let PeerMsg::Infer(f) = msg {
        let again = write(f.clone()).expect("a frame read is written again");
        assert!(again.len() <= used, "{} bytes written for {used} read", again.len());
        let back = decode_frame(&again);
        assert_eq!(back, Ok(Some((PeerMsg::Infer(as_written(&f)), again.len()))));
    }
    Some(used)
}

/// Reads frame after frame, as they come from a connection.
fn read_all(mut bytes: &[u8]) {
    while let Some(used) = read(bytes) {
        bytes = &bytes[used..];
    }
}

#[test]
fn generated_inference_frames_read_back_and_damaged_ones_within_their_bytes() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5f5f_0001,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let f = frame(rng);
            let bytes = write(f.clone()).expect("a generated frame under the cap");
            assert!(bytes.len() <= MAX_INFER_FRAME_LEN);
            let back = decode_frame(&bytes);
            assert_eq!(back, Ok(Some((PeerMsg::Infer(as_written(&f)), bytes.len()))));
            let other = write(frame(rng)).expect("a generated frame under the cap");
            let mut damaged = fuzz::damage(rng, &bytes, 4, &other);
            if rng.random_bool(0.2) {
                // Two frames in one read.
                damaged.extend(fuzz::damage(rng, &other, 2, &bytes));
            }
            read_all(&damaged);
        },
    );
}

#[test]
fn random_bodies_under_an_inference_header_read_or_refused_within_their_bytes() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5f5f_0002,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let most = *fuzz::pick(rng, &[16usize, 256, 8192]);
            let mut body = fuzz::random_bytes(rng, most);
            if rng.random_bool(0.5) && body.len() >= 2 {
                // The body's version and a subtype the reader knows, so that the reading goes past them.
                body[0] = 1;
                body[1] = rng.random_range(0..2u8);
            }
            let mut bytes = ((body.len() + 4) as u32).to_le_bytes().to_vec();
            bytes.extend_from_slice(&[INFER_KIND, 0, 0, 0]);
            bytes.extend_from_slice(&body);
            read_all(&bytes);
        },
    );
}

#[test]
fn inference_frames_over_their_cap_are_refused_from_their_header() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5f5f_0003,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            // A header over the cap, with no byte of its body or with a few: refused at once.
            let over = rng.random_range(MAX_LEN_FIELD as u32 + 1..=u32::MAX);
            let mut bytes = over.to_le_bytes().to_vec();
            bytes.push(INFER_KIND);
            bytes.extend(fuzz::random_bytes(rng, 64));
            for end in [5, bytes.len()] {
                let read = decode_frame(&bytes[..end]);
                assert_eq!(read, Err(FrameError::TooLarge { len: u64::from(over) }), "{over}");
            }
            // Up to the cap itself, with part of its body (one byte at least is missing): the reader waits for the rest.
            let at_cap = rng.random_range(HEADER as u32 - 3..=MAX_LEN_FIELD as u32);
            let mut bytes = at_cap.to_le_bytes().to_vec();
            bytes.extend_from_slice(&[INFER_KIND, 0, 0, 0]);
            bytes.extend(fuzz::random_bytes(rng, (at_cap as usize - 4).min(64)));
            assert_eq!(
                decode_frame(&bytes),
                Ok(None),
                "{at_cap} declared, {} arrived",
                bytes.len()
            );
            // A frame whose body passes the cap is not written.
            if rng.random_bool(0.01) {
                let big = InferFrame::Request(InferRequest {
                    req: 1,
                    model: "m".to_owned(),
                    version: 1,
                    sha256: [0; 32],
                    mode: InferMode::Document,
                    dimensions: 0,
                    texts: vec!["a".repeat(MAX_INFER_FRAME_LEN)],
                });
                assert!(matches!(write(big), Err(FrameError::TooLarge { .. })));
            }
        },
    );
}
