//! What the start of a BI connection negotiates and what the node reports of the session (025 FR-069, FR-092):
//! starts of any minor version of 3 with protocol options (`_pq_.*`), `options` of every form and the other
//! parameters, whole or damaged and given in pieces, and the `ParameterStatus` of the reported parameters a
//! statement changes. Whatever arrives, the connection writes whole messages; an undamaged start is answered with
//! `NegotiateProtocolVersion` exactly when it asked for more than 3.0 or sent options, then with the SASL offer or
//! the error its parameters give; and each reported change reaches the client once, in order, before the
//! statement's end, but one with a NUL, which is never announced.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod support;

use std::time::Instant;

use support::{FakeEngine, Harness, USER, config, read_all, whole_messages};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::connection::{Connection, Step};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_initial};
use teseladb_sqlwire::startup::StartupParams;

const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };
const REPORT_CASES: u64 = if cfg!(miri) { 20 } else { 10_000 };

/// The words of the drawn `options`: settings of each form, escapes and words that are none.
const OPTION_WORDS: [&str; 10] = [
    "-c",
    "auth_source=admin",
    "--search-path=public",
    "-cDateStyle=ISO",
    "-c application_name=a\\ tool",
    "statement_timeout=5",
    "--",
    "-cx",
    "\\",
    "   ",
];
/// The parameters the protocol reports, and some it does not.
const REPORTED: [&str; 8] = [
    "application_name",
    "TimeZone",
    "DateStyle",
    "IntervalStyle",
    "standard_conforming_strings",
    "integer_datetimes",
    "server_version",
    "search_path",
];
/// The characters of drawn names and values: never a NUL, which ends a string of the protocol (the reported values
/// get one now and then on purpose).
const CHARS: [char; 12] = ['a', 'Z', '_', '.', '=', ' ', '-', '\\', '/', 'ñ', '字', '😀'];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn text(rng: &mut StdRng, most: u8) -> String {
    (0..rng.random_range(0..=most)).map(|_| *fuzz::pick(rng, &CHARS)).collect()
}

/// A start: its minor version and its parameters, the protocol's options among them.
fn start(rng: &mut StdRng) -> (u16, Vec<(String, String)>) {
    let minor: u16 = match rng.random_range(0..4u8) {
        0 | 1 => 0,
        2 => *fuzz::pick(rng, &[1, 2, 3]),
        _ => rng.random(),
    };
    let mut params = Vec::new();
    for _ in 0..rng.random_range(0..8u8) {
        let param = match rng.random_range(0..8u8) {
            0 | 1 => {
                let user = if rng.random_bool(0.9) { USER.to_owned() } else { text(rng, 4) };
                ("user".to_owned(), user)
            }
            2 => ("database".to_owned(), text(rng, 8)),
            3 => {
                let words: Vec<&str> = (0..rng.random_range(0..5u8))
                    .map(|_| *fuzz::pick(rng, &OPTION_WORDS))
                    .collect();
                ("options".to_owned(), words.join(" "))
            }
            4 => (format!("_pq_.{}", text(rng, 8)), text(rng, 4)),
            5 => ("application_name".to_owned(), text(rng, 12)),
            6 => ("client_encoding".to_owned(), "UTF8".to_owned()),
            // Never an empty name: the empty string ends the parameters.
            _ => (format!("x{}", text(rng, 10)), text(rng, 10)),
        };
        params.push(param);
    }
    (minor, params)
}

fn initial(minor: u16, params: Vec<(String, String)>) -> Initial {
    match minor {
        0 => Initial::Startup { params },
        minor => Initial::StartupNewer { minor, params },
    }
}

/// What a connection answers to the undamaged start of `minor` and `params`, as messages.
fn expected_answer(minor: u16, params: &[(String, String)]) -> Vec<Backend> {
    let (options, rest): (Vec<_>, Vec<_>) =
        params.iter().cloned().partition(|(name, _)| name.starts_with("_pq_."));
    if StartupParams::from_params(&rest).is_err() {
        return Vec::new();
    }
    let mut answer = Vec::new();
    if minor > 0 || !options.is_empty() {
        answer.push(Backend::NegotiateProtocolVersion {
            newest_minor: 0,
            unrecognized: options.into_iter().map(|(name, _)| name).collect(),
        });
    }
    answer
}

/// Gives `bytes` to a new connection in pieces cut at random; what it wrote, after checking each piece of it is
/// whole messages.
fn converse(rng: &mut StdRng, bytes: &[u8]) -> Vec<u8> {
    let mut engine = FakeEngine::default();
    let mut conn = Connection::new(config(), 0);
    let mut written = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let len = rng.random_range(1..=(bytes.len() - at).min(64));
        let step = conn.receive(&bytes[at..at + len], 0, &mut engine);
        let out = conn.take_output();
        whole_messages(&out);
        written.extend_from_slice(&out);
        at += len;
        match step {
            Step::Continue => {}
            Step::StartTls => conn.tls_established(vec![0x42; 32]),
            Step::Cancel(_) | Step::Close => break,
        }
    }
    written
}

#[test]
fn starts_of_any_minor_version_with_protocol_options_are_negotiated_and_answered_whole() {
    let start_time = Instant::now();
    fuzz::run(
        budget(),
        0x4e45_474f,
        CASES,
        || start_time.elapsed(),
        |rng: &mut StdRng| {
            let (minor, params) = start(rng);
            let message = initial(minor, params.clone());
            let mut bytes = Vec::new();
            message.write(&mut bytes);
            let read = read_initial(&bytes).expect("a start the client writes reads");
            assert_eq!(read, Some((message, bytes.len())));
            let answer = read_all(&converse(rng, &bytes));
            let expected = expected_answer(minor, &params);
            let rest_ok = StartupParams::from_params(
                &params
                    .iter()
                    .filter(|(n, _)| !n.starts_with("_pq_."))
                    .cloned()
                    .collect::<Vec<_>>(),
            )
            .is_ok();
            if rest_ok {
                assert_eq!(answer[..expected.len()], expected[..], "{params:?}");
                assert!(
                    matches!(answer.get(expected.len()), Some(Backend::AuthenticationSasl(_))),
                    "{params:?}: {answer:?}"
                );
            } else {
                assert!(matches!(answer.as_slice(), [Backend::ErrorResponse(_)]), "{answer:?}");
            }
        },
    );
}

#[test]
fn damaged_starts_are_answered_with_whole_messages() {
    let start_time = Instant::now();
    fuzz::run(
        budget(),
        0x4e45_4750,
        CASES,
        || start_time.elapsed(),
        |rng: &mut StdRng| {
            let (minor, params) = start(rng);
            let mut bytes = Vec::new();
            initial(minor, params).write(&mut bytes);
            let (other_minor, other_params) = start(rng);
            let mut other = Vec::new();
            initial(other_minor, other_params).write(&mut other);
            if rng.random_bool(0.2) {
                // A major version other than 3, or a request code, in the version's place.
                let version: u32 = rng.random();
                if bytes.len() >= 8 {
                    bytes[4..8].copy_from_slice(&version.to_be_bytes());
                }
            }
            let damaged = fuzz::damage(rng, &bytes, 4, &other);
            if let Ok(Some((message, used))) = read_initial(&damaged) {
                // What reads is written back as it read.
                let mut again = Vec::new();
                message.write(&mut again);
                assert_eq!(read_initial(&again), Ok(Some((message, again.len()))), "{damaged:?}");
                assert!(used <= damaged.len());
            }
            converse(rng, &damaged);
        },
    );
}

#[test]
fn each_reported_change_reaches_the_client_once_in_order_before_the_statements_end() {
    let mut h = Harness::ready(FakeEngine::with_user(USER, "admin"));
    let start_time = Instant::now();
    fuzz::run(
        budget(),
        0x4e45_4751,
        REPORT_CASES,
        || start_time.elapsed(),
        |rng: &mut StdRng| {
            let changes: Vec<(String, String)> = (0..rng.random_range(0..4u8))
                .map(|_| {
                    let name = if rng.random_bool(0.9) {
                        (*fuzz::pick(rng, &REPORTED)).to_owned()
                    } else {
                        text(rng, 12)
                    };
                    let mut value = text(rng, 16);
                    if rng.random_bool(0.1) {
                        // A NUL, which the engine should never report: the connection must not announce it.
                        let at = rng.random_range(0..=value.chars().count());
                        let at = value.char_indices().nth(at).map_or(value.len(), |(i, _)| i);
                        value.insert(at, '\0');
                    }
                    (name, value)
                })
                .collect();
            let announced: Vec<(String, String)> = changes
                .iter()
                .filter(|(name, value)| !name.contains('\0') && !value.contains('\0'))
                .cloned()
                .collect();
            let answer = match rng.random_range(0..3u8) {
                0 => {
                    h.engine.on_set = changes.clone();
                    h.send(&[Frontend::Query("SET application_name = 'x'".into())])
                }
                1 => {
                    h.engine.changed = changes.clone();
                    h.send(&[Frontend::Query("SELECT n FROM t".into())])
                }
                _ => {
                    h.engine.changed = changes.clone();
                    h.send(&[
                        Frontend::Parse {
                            name: String::new(),
                            query: "SELECT $1".into(),
                            param_types: vec![20],
                        },
                        Frontend::Bind {
                            portal: String::new(),
                            statement: String::new(),
                            param_formats: vec![1],
                            params: vec![Some(7i64.to_be_bytes().to_vec())],
                            result_formats: vec![1],
                        },
                        Frontend::Execute { portal: String::new(), max_rows: 0 },
                        Frontend::Sync,
                    ])
                }
            };
            let reported: Vec<(String, String)> = answer
                .iter()
                .filter_map(|m| match m {
                    Backend::ParameterStatus { name, value } => Some((name.clone(), value.clone())),
                    _ => None,
                })
                .collect();
            assert_eq!(reported, announced, "{answer:?}");
            let last_status =
                answer.iter().rposition(|m| matches!(m, Backend::ParameterStatus { .. }));
            let end = answer.iter().position(|m| matches!(m, Backend::CommandComplete(_)));
            if let (Some(status), Some(end)) = (last_status, end) {
                assert!(status < end, "a change reported after the statement's end: {answer:?}");
            }
            assert!(matches!(answer.last(), Some(Backend::ReadyForQuery(_))), "{answer:?}");
            assert!(h.engine.changed.is_empty() && h.engine.on_set.is_empty());
            // The engine's records of what ran would otherwise grow for the whole run.
            h.engine.executed.clear();
            h.engine.sessions.clear();
        },
    );
}
