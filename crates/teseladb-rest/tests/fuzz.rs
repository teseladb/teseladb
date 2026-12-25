//! Fuzzing of the Extended JSON and BSON bodies and of the REST request path (019 T004, FR-029,
//! SC-006): valid bodies, mutated (bit flips, cuts, growth, bytes spliced from other bodies),
//! must be read or refused with `400`, never panic; a body that reads writes back in canonical
//! Extended JSON and reads again to the same document. Each mutated body also goes through
//! [`handle`] on a random route with a random `Content-Type` and `Accept`.
//!
//! By default a few seconds run with fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with
//! seeds that change every round (the 24-hour run of SC-006), and `TESELADB_FUZZ_SEED` replays
//! one seed.

use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{Answer, Executor, handle};
use teseladb_rest::error::{BAD_VALUE, CommandError};
use teseladb_rest::media::{
    ARROW_STREAM, BSON, CANONICAL_JSON, Format, JSON, MAX_MESSAGE_SIZE, decode, encode,
};
use teseladb_rest::routes::{Op, ROUTES};
use teseladb_rest::statement::{Ask, Batch, Column};
use teseladb_types::Rng;

const DEFAULT_ROUNDS: u64 = 20_000;

/// Valid bodies the mutations start from.
const SEEDS: [&str; 6] = [
    r#"{"sql":"select $1","parameters":[{"$numberLong":"9007199254740993"},null,true],"batchSize":10}"#,
    r#"{"sql":"s","parameters":[{"$oid":"5f0c8a7b1c9d440000a1b2c3"},{"$date":"2026-11-02T10:00:00Z"}]}"#,
    r#"{"sql":"s","parameters":[{"$numberDecimal":"1.5E+3"},{"$binary":{"base64":"AAE=","subType":"04"}}]}"#,
    r#"{"sql":"s","parameters":[{"$regularExpression":{"pattern":"^a","options":"i"}},["a",[1]]],"maxTimeMS":7}"#,
    r#"{"sql":"s","parameters":[{"$numberDouble":"-Infinity"},{"$timestamp":{"t":1,"i":2}}],"database":"app"}"#,
    r#"{"k":{"$minKey":1},"m":{"$maxKey":1},"c":{"$code":"x"},"s":{"$symbol":"y"},"u":{"$undefined":true}}"#,
];

/// Bytes that move Extended JSON into interesting states.
const TOKENS: [&[u8]; 14] = [
    b"{",
    b"}",
    b"[",
    b"]",
    b"\"",
    b":",
    b",",
    b"\\u",
    b"null",
    b"-0.5e999",
    b"\xff",
    b"{\"$numberLong\":",
    b"{\"$oid\":\"",
    b"{\"$date\":{\"$numberLong\":\"",
];

const HEADERS: [Option<&str>; 6] =
    [None, Some(JSON), Some(CANONICAL_JSON), Some(BSON), Some(ARROW_STREAM), Some("text/x")];

/// Answers a statement with its own text and its parameters as a row, and has no cursor.
struct Echo;

impl Executor for Echo {
    fn run(&mut self, _: &str, ask: Ask) -> Result<Batch, CommandError> {
        let row: Vec<_> = std::iter::once(Some(ask.text.into_bytes()))
            .chain(ask.values.into_iter().map(|v| v.map(String::into_bytes)))
            .collect();
        let kinds = [16, 20, 21, 23, 25, 26, 700, 701];
        let column = |i: usize| Column {
            name: "c".to_owned(),
            kind: kinds[i % kinds.len()],
            type_name: "t".to_owned(),
        };
        Ok(Batch { columns: (0..row.len()).map(column).collect(), rows: vec![row], cursor: 0 })
    }
    fn next(&mut self, _: i64, rows: usize) -> Result<Batch, CommandError> {
        Err(CommandError::new(BAD_VALUE, rows.to_string()))
    }
    fn kill(&mut self, _: i64) -> Result<(), CommandError> {
        Ok(())
    }
    fn node(&self) -> u64 {
        1
    }
    fn forward(&mut self, _: u64, _: &Request) -> Option<Response> {
        None
    }
}

fn mutate(rng: &mut Rng, start: &[u8]) -> Vec<u8> {
    let mut m = start.to_vec();
    for _ in 0..rng.range(1, 5) {
        let at = rng.range(0, m.len() as u64 + 1) as usize;
        match rng.range(0, 5) {
            0 if !m.is_empty() => {
                let i = at.min(m.len() - 1);
                m[i] ^= 1 << rng.range(0, 8);
            }
            1 => m.truncate(at),
            2 => {
                let t = TOKENS[rng.range(0, TOKENS.len() as u64) as usize];
                m.splice(at..at, t.iter().copied());
            }
            3 => {
                let other = SEEDS[rng.range(0, SEEDS.len() as u64) as usize].as_bytes();
                let from = rng.range(0, other.len() as u64) as usize;
                let to = rng.range(from as u64, other.len() as u64 + 1) as usize;
                m.splice(at..at, other[from..to].iter().copied());
            }
            _ => {
                let mut extra = vec![0u8; rng.range(1, 8) as usize];
                rng.fill(&mut extra);
                m.splice(at..at, extra);
            }
        }
    }
    m
}

/// Whether a name appears twice in `doc` or in a document inside it.
fn duplicated(doc: &Document) -> bool {
    fn value(v: &Value) -> bool {
        match v {
            Value::Document(d) => duplicated(d),
            Value::Array(vs) => vs.iter().any(value),
            Value::JavaScriptWithScope { scope, .. } => duplicated(scope),
            _ => false,
        }
    }
    let mut names: Vec<&str> = doc.iter().map(|(k, _)| k).collect();
    names.sort_unstable();
    names.windows(2).any(|w| w[0] == w[1]) || doc.iter().any(|(_, v)| value(v))
}

/// A body that reads writes back and reads again to itself.
fn round_trips(body: &[u8], format: Format) {
    let Ok(doc) = decode(body, format) else { return };
    for out in [Format::Canonical, Format::Bson] {
        let bytes = encode(&doc, out).expect("a document that read writes back");
        let again = match decode(&bytes, out) {
            Ok(d) => d,
            // BSON allows a name twice, Extended JSON refuses it when reading.
            Err(e) => {
                assert!(out != Format::Bson && duplicated(&doc), "{e:?}");
                continue;
            }
        };
        // Compared in the output format: NaN is not equal to itself as a value, and Extended
        // JSON writes every NaN as `"NaN"`, without the payload bits BSON may carry.
        assert_eq!(encode(&again, out).ok(), Some(bytes), "{out:?}");
    }
}

fn round(seed: u64) {
    let run = std::panic::AssertUnwindSafe(|| {
        let mut rng = Rng::new(seed);
        let start = SEEDS[rng.range(0, SEEDS.len() as u64) as usize];
        // Half the rounds mutate the BSON of the seed instead of its text.
        let bson = rng
            .chance(0.5)
            .then(|| decode(start.as_bytes(), Format::Relaxed).ok())
            .flatten()
            .and_then(|d| encode(&d, Format::Bson).ok());
        let body = match &bson {
            Some(b) => mutate(&mut rng, b),
            None => mutate(&mut rng, start.as_bytes()),
        };
        for f in [Format::Relaxed, Format::Canonical, Format::Bson] {
            round_trips(&body, f);
        }
        let route = ROUTES[rng.range(0, ROUTES.len() as u64) as usize];
        let head = String::from_utf8_lossy(&body[..body.len().min(12)]);
        let id = match route.op {
            Op::NextRows => {
                format!("1.{}?batchSize={head}", teseladb_rest::cursors::cursor_id(1, 7))
            }
            _ => head.replace(['/', '?', '%', '#'], "_"),
        };
        let path = route.path.replace("{id}", &id);
        let mut req = Request::new(route.method, &format!("/v1{path}")).body(body.clone());
        if let Some(t) = HEADERS[rng.range(0, HEADERS.len() as u64) as usize] {
            req = req.header("Content-Type", t);
        }
        if let Some(t) = HEADERS[rng.range(0, HEADERS.len() as u64) as usize] {
            req = req.header("Accept", t);
        }
        match handle(&req, &mut Echo) {
            Answer::Whole(r) => {
                assert!((200..600).contains(&r.status), "{}", r.status);
                assert!(r.body.len() <= MAX_MESSAGE_SIZE);
            }
            Answer::Rows(_, mut rows) => while let Ok(Some(_)) = rows.next(&mut Echo) {},
        }
    });
    if std::panic::catch_unwind(run).is_err() {
        panic!("finding: replay with TESELADB_FUZZ_SEED={seed}");
    }
}

#[test]
fn bodies_and_requests_survive_mutation() {
    for s in SEEDS {
        let format = Format::Relaxed;
        assert!(decode(s.as_bytes(), format).is_ok(), "{s}");
    }
    if let Some(seed) = std::env::var("TESELADB_FUZZ_SEED").ok().and_then(|s| s.parse().ok()) {
        round(seed);
        return;
    }
    let secs = std::env::var("TESELADB_FUZZ_SECS").ok().and_then(|s| s.parse::<u64>().ok());
    match secs {
        None => (0..DEFAULT_ROUNDS).for_each(round),
        Some(secs) => {
            let end = Instant::now() + Duration::from_secs(secs);
            let mut seed = u64::from(std::process::id()) << 32;
            while Instant::now() < end {
                round(seed);
                seed += 1;
            }
            eprintln!("fuzz: {} rounds without findings", seed & 0xffff_ffff);
        }
    }
}
