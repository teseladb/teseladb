//! The start of a connection of the BI protocol against damaged bytes (025 FR-069 to FR-071, FR-092): a client's
//! whole conversation (requests of encryption, the start message, the SCRAM exchange with and without channel
//! binding, and the first queries), recorded once from a real exchange, then damaged and given to a new
//! connection in pieces cut at random, at times that pass the deadline of the start or not. Whatever arrives, the
//! connection answers, closes or asks for TLS, never panics, and writes only whole messages. The parameters of the
//! start and the SASL server are fuzzed on their own as well.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod support;

use std::collections::HashMap;
use std::time::Instant;

use support::{FakeEngine, PASSWORD, USER, config, credentials, int_column, read_all};
use teseladb_auth::scram::{ClientSession, Credentials, Mechanism};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::auth::{SCRAM_SHA_256, SCRAM_SHA_256_PLUS, SaslServer, SaslStep};
use teseladb_sqlwire::connection::{Connection, START_DEADLINE_MS, Step};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, Target, read_backend};
use teseladb_sqlwire::startup::StartupParams;
use teseladb_sqlwire::types::Value;

const CASES: u64 = if cfg!(miri) { 20 } else { 5_000 };
const PARAMS_CASES: u64 = if cfg!(miri) { 200 } else { 50_000 };
/// The hash of the server's certificate the fake TLS gives.
const BINDING: [u8; 32] = [0x42; 32];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The engine of the tests with the user's credentials already derived: deriving them is the slow part.
fn engine(creds: &Credentials) -> FakeEngine {
    let mut users = HashMap::new();
    users.insert((USER.to_owned(), "admin".to_owned()), creds.clone());
    let mut results = HashMap::new();
    results.insert(
        "SELECT n FROM t".to_owned(),
        (vec![int_column("n")], (1..=5).map(|n| vec![Value::Int64(n)]).collect()),
    );
    results.insert("SELECT $1".to_owned(), (vec![int_column("x")], Vec::new()));
    FakeEngine { users, results, ..FakeEngine::default() }
}

fn written(messages: &[Frontend]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for m in messages {
        m.write(&mut bytes);
    }
    bytes
}

/// What a client sends from its first byte, recorded against a connection: over TLS with the bound mechanism, or
/// in clear with the plain one. The node's part of the nonce is fixed, so the same bytes authenticate again.
struct Conversation {
    /// The client's messages, each as one piece.
    pieces: Vec<Vec<u8>>,
    /// The SASL initial response and the client's last SCRAM message.
    sasl: (Vec<u8>, Vec<u8>),
    /// Whether it ran over TLS, bound to [`BINDING`].
    tls: bool,
}

fn record(creds: &Credentials, tls: bool) -> Conversation {
    let mut engine = engine(creds);
    let mut conn = Connection::new(config(), 0);
    let mut pieces = Vec::new();
    let mut send = |conn: &mut Connection, engine: &mut FakeEngine, bytes: Vec<u8>| {
        let step = conn.receive(&bytes, 0, engine);
        pieces.push(bytes);
        (step, conn.take_output())
    };
    if tls {
        let mut request = Vec::new();
        Initial::SslRequest.write(&mut request);
        let (step, _) = send(&mut conn, &mut engine, request);
        assert_eq!(step, Step::StartTls);
        conn.tls_established(BINDING.to_vec());
    }
    let mut start = Vec::new();
    Initial::Startup {
        params: vec![
            ("user".into(), USER.into()),
            ("database".into(), "shop".into()),
            ("application_name".into(), "a tool".into()),
            ("options".into(), "-c auth_source=admin --search-path=public".into()),
        ],
    }
    .write(&mut start);
    let (_, offer) = send(&mut conn, &mut engine, start);
    assert!(matches!(read_all(&offer).as_slice(), [Backend::AuthenticationSasl(_)]));

    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password("", PASSWORD, false).expect("a password");
    let (mut client, first, mechanism) = if tls {
        let (client, first) = ClientSession::start_with_channel_binding(
            mech,
            "",
            &prepared,
            "clientnonce",
            "tls-server-end-point",
            &BINDING,
        );
        (client, first, SCRAM_SHA_256_PLUS)
    } else {
        let (client, first) = ClientSession::start(mech, "", &prepared, "clientnonce");
        (client, first, SCRAM_SHA_256)
    };
    let mut initial = mechanism.as_bytes().to_vec();
    initial.push(0);
    initial.extend_from_slice(&i32::try_from(first.len()).expect("short").to_be_bytes());
    initial.extend_from_slice(&first);
    let (_, answer) = send(&mut conn, &mut engine, written(&[Frontend::Password(initial.clone())]));
    let answer = read_all(&answer);
    let Some(Backend::AuthenticationSaslContinue(server_first)) = answer.first() else {
        panic!("the node did not continue the exchange: {answer:?}");
    };
    let last = client.respond(server_first).expect("the node's first message");
    let (_, answer) = send(&mut conn, &mut engine, written(&[Frontend::Password(last.clone())]));
    assert!(matches!(read_all(&answer).last(), Some(Backend::ReadyForQuery(_))), "{answer:?}");
    assert!(conn.is_ready());

    send(&mut conn, &mut engine, written(&[Frontend::Query("SELECT n FROM t".into())]));
    send(
        &mut conn,
        &mut engine,
        written(&[
            Frontend::Parse { name: "s".into(), query: "SELECT $1".into(), param_types: vec![20] },
            Frontend::Bind {
                portal: "p".into(),
                statement: "s".into(),
                param_formats: vec![1],
                params: vec![Some(7i64.to_be_bytes().to_vec())],
                result_formats: vec![1],
            },
            Frontend::Describe { target: Target::Portal, name: "p".into() },
            Frontend::Execute { portal: "p".into(), max_rows: 1 },
            Frontend::Sync,
        ]),
    );
    send(&mut conn, &mut engine, written(&[Frontend::Terminate]));
    Conversation { pieces, sasl: (initial, last), tls }
}

/// Checks that the node wrote whole messages. The one-byte answers to the requests of encryption (`S`, `N`) come
/// before them and are not messages.
fn whole_messages(mut out: &[u8]) {
    loop {
        let mut rest = out;
        let mut whole = true;
        while !rest.is_empty() {
            match read_backend(rest) {
                Ok(Some((_, used))) => rest = &rest[used..],
                _ => {
                    whole = false;
                    break;
                }
            }
        }
        if whole {
            return;
        }
        match out.split_first() {
            Some((b'S' | b'N', after)) => out = after,
            _ => panic!("the node wrote a partial or wrong message: {out:?}"),
        }
    }
}

/// Gives `bytes` to a new connection in pieces cut at random; true when the connection authenticated at some
/// point. With `faults`, time jumps ahead now and then (past the deadline of the start or not) and statements are
/// cancelled.
fn converse(rng: &mut StdRng, creds: &Credentials, bytes: &[u8], faults: bool) -> bool {
    let mut engine = engine(creds);
    let mut conn = Connection::new(config(), 0);
    let mut now = 0u64;
    let mut at = 0;
    let mut authenticated = false;
    while at < bytes.len() {
        let len = rng.random_range(1..=(bytes.len() - at).min(256));
        if faults && rng.random_bool(0.02) {
            now += rng.random_range(0..2 * START_DEADLINE_MS);
        }
        let step = conn.receive(&bytes[at..at + len], now, &mut engine);
        whole_messages(&conn.take_output());
        authenticated |= conn.is_ready();
        at += len;
        match step {
            Step::Continue => {}
            Step::StartTls => conn.tls_established(BINDING.to_vec()),
            Step::Cancel(_) | Step::Close => break,
        }
        if faults && rng.random_bool(0.01) {
            conn.cancel();
        }
    }
    authenticated
}

#[test]
fn a_damaged_conversation_gets_answers_or_a_close_from_its_first_byte() {
    let creds = credentials(PASSWORD);
    let conversations = [record(&creds, false), record(&creds, true)];
    // The recorded bytes authenticate again, whole and in pieces.
    let mut rng = StdRng::seed_from_u64(1);
    for c in &conversations {
        assert!(converse(&mut rng, &creds, &c.pieces.concat(), false), "tls: {}", c.tls);
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5354_4152,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let conversation = fuzz::pick(rng, &conversations);
            let pieces = &conversation.pieces;
            let mut bytes = Vec::new();
            for (i, piece) in pieces.iter().enumerate() {
                if rng.random_bool(0.1) {
                    // A piece of the conversation damaged on its own, or left out.
                    if rng.random_bool(0.5) {
                        let other = fuzz::pick(rng, pieces);
                        bytes.extend(fuzz::damage(rng, piece, 3, other));
                    }
                    continue;
                }
                bytes.extend_from_slice(piece);
                if i + 1 < pieces.len() && rng.random_bool(0.02) {
                    // A piece twice: a second start, a third SCRAM message.
                    bytes.extend_from_slice(piece);
                }
            }
            if rng.random_bool(0.3) {
                let other = fuzz::pick(rng, pieces);
                bytes = fuzz::damage(rng, &bytes, 2, other);
            }
            converse(rng, &creds, &bytes, true);
        },
    );
}

#[test]
fn damaged_sasl_messages_end_in_a_step_or_an_error() {
    let creds = credentials(PASSWORD);
    let conversations = [record(&creds, false), record(&creds, true)];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5341_534c,
        CASES * 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let conversation = fuzz::pick(rng, &conversations);
            let (initial, last) = &conversation.sasl;
            let binding = (conversation.tls || rng.random_bool(0.2)).then(|| BINDING.to_vec());
            let mut server = SaslServer::new(binding, "servernonce".into(), [7; 32]);
            let known = rng.random_bool(0.8).then(|| creds.clone());
            let user = *fuzz::pick(rng, &[USER, "", "nobody", "ana\0"]);
            let first = if rng.random_bool(0.8) {
                fuzz::damage(rng, initial, 3, last)
            } else {
                initial.clone()
            };
            let Ok(SaslStep::Continue(_)) = server.step(&first, user, known.clone()) else {
                return;
            };
            let second = if rng.random_bool(0.8) {
                fuzz::damage(rng, last, 3, initial)
            } else {
                last.clone()
            };
            let _ = server.step(&second, user, known.clone());
            // Nothing is taken after the end of the exchange.
            assert!(server.step(&second, user, known).is_err());
        },
    );
}

/// Words of the parameter `options`, with its escapes and its forms.
const OPTION_WORDS: [&str; 14] = [
    "-c",
    "-cauth_source=admin",
    "--search-path=public",
    "auth_source=x",
    "=",
    "-c=",
    "\\",
    "\\ ",
    " ",
    "\t",
    "--",
    "-c a=b",
    "é=ü",
    "\u{0}",
];
const NAMES: [&str; 8] =
    ["user", "database", "options", "application_name", "client_encoding", "DateStyle", "", "user"];

#[test]
fn any_parameters_of_a_start_give_a_session_or_an_error() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5041_524d,
        PARAMS_CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let params: Vec<(String, String)> = (0..rng.random_range(0..6usize))
                .map(|_| {
                    let name = (*fuzz::pick(rng, &NAMES)).to_owned();
                    let value: String = (0..rng.random_range(0..5usize))
                        .map(|_| *fuzz::pick(rng, &OPTION_WORDS))
                        .collect();
                    (name, value)
                })
                .collect();
            if let Ok(started) = StartupParams::from_params(&params) {
                assert!(!started.user.is_empty());
                let announced = started.parameter_status("0.3.0", "UTC");
                assert!(!announced.is_empty());
            }
        },
    );
}
