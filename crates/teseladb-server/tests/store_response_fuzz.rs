//! The reader of the archive store's answers on a kept connection (025 FR-062, FR-092, security review R54): an
//! answer framed by its length, in chunks (sizes in either case, extensions, trailers), to a `HEAD`, without a body
//! (204, 304) or after interim answers, followed by the first bytes of whatever comes next, arriving in pieces of
//! any size. The reader gives the answer as it was written once its last byte arrives, and the bytes it took past it
//! (`leftover`, which decides whether the connection carries the next request) are exactly those of the pieces it
//! was fed beyond the answer. Damaged answers give an answer, wait for more or fail, never panic, and the reader holds
//! at most a bound proportional to the bytes it was fed.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_http::http1::{Limits, Response, ResponseReader};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

// The server installs the engine's global allocator, so this crate cannot count allocations with
// `peak_allocator!`: the bound is on what the answer the reader gives holds, at most the bytes it was fed.
const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };
const LIMITS: Limits = Limits { max_head: 4096, max_body: 1 << 16 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// An answer: its bytes, what the reader gives of it, and whether it answers a `HEAD`.
struct Answer {
    bytes: Vec<u8>,
    response: Response,
    head: bool,
}

fn head_bytes(status: u16, reason: &str, headers: &[(String, String)]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn body(rng: &mut StdRng) -> Vec<u8> {
    let len = *fuzz::pick(rng, &[0usize, 1, 17, 300, 5000]);
    (0..len).map(|i| (i % 7) as u8 + b'a').collect()
}

/// `body` in chunks of random sizes, each size in either case and some with an extension, then trailers.
fn chunked(rng: &mut StdRng, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let size = rng.random_range(1..=rest.len().min(600));
        let digits = if rng.random_bool(0.5) { format!("{size:x}") } else { format!("{size:X}") };
        let ext = if rng.random_bool(0.2) { ";name=value" } else { "" };
        out.extend_from_slice(format!("{digits}{ext}\r\n").as_bytes());
        out.extend_from_slice(&rest[..size]);
        out.extend_from_slice(b"\r\n");
        rest = &rest[size..];
    }
    out.extend_from_slice(b"0\r\n");
    if rng.random_bool(0.3) {
        out.extend_from_slice(b"X-Checksum: abc\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

fn answer(rng: &mut StdRng) -> Answer {
    let mut headers = vec![("Server".to_owned(), "store".to_owned())];
    if rng.random_bool(0.3) {
        let value = *fuzz::pick(rng, &["close", "keep-alive", "Keep-Alive, Close"]);
        headers.push(("Connection".to_owned(), value.to_owned()));
    }
    let mut bytes = Vec::new();
    // Interim answers first, which the reader skips.
    for _ in 0..rng.random_range(0..3u8) {
        if rng.random_bool(0.3) {
            bytes.extend(head_bytes(100, "Continue", &[]));
        }
    }
    let (status, reason) = *fuzz::pick(
        rng,
        &[
            (200, "OK"),
            (206, "Partial Content"),
            (404, "Not Found"),
            (204, "No Content"),
            (304, "Not Modified"),
        ],
    );
    let head = rng.random_bool(0.15);
    let body = if head || status == 204 || status == 304 { Vec::new() } else { body(rng) };
    let mut with = headers.clone();
    if !head && status != 204 && status != 304 && rng.random_bool(0.5) {
        with.push(("Transfer-Encoding".to_owned(), "chunked".to_owned()));
        bytes.extend(head_bytes(status, reason, &with));
        bytes.extend(chunked(rng, &body));
    } else {
        // A HEAD's answer names the length of the body it does not carry.
        let named = if head { 1234 } else { body.len() };
        with.push(("Content-Length".to_owned(), named.to_string()));
        bytes.extend(head_bytes(status, reason, &with));
        bytes.extend_from_slice(&body);
    }
    let response = Response { status, reason: reason.to_owned(), headers: with, body };
    Answer { bytes, response, head }
}

fn reader(head: bool) -> ResponseReader {
    if head { ResponseReader::for_head(LIMITS) } else { ResponseReader::new(LIMITS) }
}

/// The bytes of text an answer holds: its reason, its fields' names and values, and its body, each read from the
/// bytes fed.
fn held(response: &Response) -> usize {
    response.reason.len()
        + response.headers.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>()
        + response.body.len()
}

/// Cuts `bytes` in pieces of random sizes.
fn pieces(rng: &mut StdRng, bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let most = *fuzz::pick(rng, &[1usize, 7, 64, 4096]);
        let size = rng.random_range(1..=rest.len().min(most));
        out.push(rest[..size].to_vec());
        rest = &rest[size..];
    }
    out
}

#[test]
fn an_answer_in_any_pieces_reads_whole_and_leaves_exactly_what_came_after_it() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4c45_4654,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let answer = answer(rng);
            let mut all = answer.bytes.clone();
            // The first bytes of whatever follows: another answer, or noise.
            let after: Vec<u8> = match rng.random_range(0..3u8) {
                0 => Vec::new(),
                1 => b"HTTP/1.1 200 OK\r\n".to_vec(),
                _ => fuzz::random_bytes(rng, 40),
            };
            all.extend_from_slice(&after);
            let mut reader = reader(answer.head);
            let mut fed = 0usize;
            let mut given = None;
            for piece in pieces(rng, &all) {
                fed += piece.len();
                if let Some(r) = reader.feed(&piece).expect("a well-formed answer") {
                    given = Some(r);
                    break;
                }
            }
            let given = given.expect("the answer ends where its framing says");
            assert_eq!(given, answer.response);
            assert!(fed >= answer.bytes.len());
            assert_eq!(reader.leftover(), fed - answer.bytes.len(), "the bytes past the answer");
        },
    );
}

#[test]
fn damaged_answers_give_an_answer_wait_or_fail_within_the_bytes_fed() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4c45_4655,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (a, b) = (answer(rng), answer(rng));
            let bytes = fuzz::damage(rng, &a.bytes, 6, &b.bytes);
            let mut reader = reader(a.head);
            let mut fed = 0usize;
            for piece in pieces(rng, &bytes) {
                fed += piece.len();
                match reader.feed(&piece) {
                    Ok(Some(response)) => {
                        assert!(reader.leftover() <= fed);
                        assert!(response.body.len() <= LIMITS.max_body);
                        assert_bounded(
                            held(&response),
                            fed,
                            1,
                            0,
                            "an answer of the archive store",
                        );
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        // A failed reader keeps failing.
                        assert_eq!(reader.feed(b"more"), Err(error));
                        return;
                    }
                }
            }
            if let Ok(response) = reader.finish() {
                assert!(response.body.len() <= LIMITS.max_body);
                assert_bounded(held(&response), fed, 1, 0, "an answer ended by its close");
            }
        },
    );
}
