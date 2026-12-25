//! The server's side of a SASL exchange (036 FR-002): its offer, a whole exchange with and without channel binding, each
//! malformed message, and damaged ones, which end in a step or an error and never in a panic.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that change
//! every batch, and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_auth::scram::{ClientSession, Credentials, Mechanism, TLS_SERVER_END_POINT};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::auth::{SCRAM_SHA_256, SCRAM_SHA_256_PLUS, SaslServer, SaslStep, failed};
use teseladb_sqlwire::errors::{SqlError, sqlstate};
use teseladb_sqlwire::messages::Backend;

const PASSWORD: &str = "pencil";
const USER: &str = "ana";
const CASES: u64 = if cfg!(miri) { 80 } else { 20_000 };
/// The hash of the server's certificate.
const BINDING: [u8; 32] = [0x42; 32];
const SALT: &[u8] = b"0123456789abcdef0123456789ab";

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn credentials(password: &str) -> Credentials {
    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password(USER, password, false).unwrap();
    Credentials::derive(mech, &prepared, SALT, 4096)
}

/// The SASL initial response of `mechanism` with the client's first message.
fn initial_response(mechanism: &str, first: &[u8]) -> Vec<u8> {
    let mut out = mechanism.as_bytes().to_vec();
    out.push(0);
    out.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
    out.extend_from_slice(first);
    out
}

fn sasl(binding: Option<&[u8]>) -> SaslServer {
    SaslServer::new(binding.map(<[u8]>::to_vec), "servernonce".into(), [3; 32])
}

fn code_of(result: Result<SaslStep, SqlError>) -> &'static str {
    result.expect_err("the step is refused").code
}

/// What a client sends in an exchange that ends well. The server's part of the nonce is fixed, so the same bytes
/// authenticate again.
struct Conversation {
    initial: Vec<u8>,
    last: Vec<u8>,
    bound: bool,
}

fn record(creds: &Credentials, bound: bool) -> Conversation {
    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password("", PASSWORD, false).unwrap();
    let nonce = "clientnonce";
    let ((mut client, first), name) = if bound {
        let binding = TLS_SERVER_END_POINT;
        let started = ClientSession::start_with_channel_binding(
            mech, "", &prepared, nonce, binding, &BINDING,
        );
        (started, SCRAM_SHA_256_PLUS)
    } else {
        (ClientSession::start(mech, "", &prepared, nonce), SCRAM_SHA_256)
    };
    let mut server =
        SaslServer::new(bound.then(|| BINDING.to_vec()), "servernonce".into(), [7; 32]);
    let initial = initial_response(name, &first);
    let Ok(SaslStep::Continue(answer)) = server.step(&initial, USER, Some(creds.clone())) else {
        panic!("the server did not continue the exchange");
    };
    let last = client.respond(&answer).unwrap();
    let Ok(SaslStep::Done(end)) = server.step(&last, USER, Some(creds.clone())) else {
        panic!("the server did not take the password");
    };
    client.verify(&end).unwrap();
    Conversation { initial, last, bound }
}

#[test]
fn errors_carry_their_severity_code_message_and_place() {
    let error = SqlError::error(sqlstate::SYNTAX_ERROR, "bad").at(7);
    assert_eq!(error.to_string(), "ERROR 42601: bad");
    assert_eq!(
        error.response(),
        Backend::ErrorResponse(vec![
            (b'S', "ERROR".into()),
            (b'V', "ERROR".into()),
            (b'C', "42601".into()),
            (b'M', "bad".into()),
            (b'P', "7".into()),
        ])
    );
    let fatal = SqlError::fatal(sqlstate::CONNECTION_TIMEOUT, "late");
    assert_eq!(fatal.to_string(), "FATAL 08006: late");
    assert_eq!(fatal.position, None);
    let as_error: &dyn std::error::Error = &fatal;
    assert!(as_error.source().is_none());
    assert_eq!(failed().code, sqlstate::INVALID_PASSWORD);
}

#[test]
fn the_offer_names_the_bound_mechanism_only_over_tls() {
    assert_eq!(sasl(None).offer(), Backend::AuthenticationSasl(vec![SCRAM_SHA_256.into()]));
    assert_eq!(
        sasl(Some(b"cert")).offer(),
        Backend::AuthenticationSasl(vec![SCRAM_SHA_256_PLUS.into(), SCRAM_SHA_256.into()])
    );
}

#[test]
fn a_sasl_initial_response_that_breaks_its_grammar_is_a_protocol_violation() {
    let violation = sqlstate::PROTOCOL_VIOLATION;
    assert_eq!(code_of(sasl(None).step(b"SCRAM-SHA-256", USER, None)), violation);
    assert_eq!(code_of(sasl(None).step(&[0xff, 0, 0, 0, 0, 0], USER, None)), violation);
    assert_eq!(code_of(sasl(None).step(b"SCRAM-SHA-256\0\0\0", USER, None)), violation);
    let mut long = b"SCRAM-SHA-256\0".to_vec();
    long.extend_from_slice(&5i32.to_be_bytes());
    long.extend_from_slice(b"abc");
    assert_eq!(code_of(sasl(None).step(&long, USER, None)), violation);
    let garbage = initial_response(SCRAM_SHA_256, b"garbage");
    assert_eq!(code_of(sasl(None).step(&garbage, USER, None)), violation);
}

#[test]
fn a_sasl_message_after_the_exchange_ended_is_out_of_order() {
    let mut server = sasl(None);
    assert!(server.step(b"no terminator", USER, None).is_err());
    let err = server.step(&initial_response(SCRAM_SHA_256, b"n,,n=,r=abc"), USER, None);
    let err = err.expect_err("the exchange ended");
    assert_eq!(err.code, sqlstate::PROTOCOL_VIOLATION);
    assert!(err.message.contains("out of order"), "{}", err.message);
}

#[test]
fn a_mechanism_that_disagrees_with_its_binding_fails_like_a_bad_password() {
    let invalid = sqlstate::INVALID_PASSWORD;
    // Over TLS a client that thinks the node cannot bind was given a changed offer.
    let downgraded = initial_response(SCRAM_SHA_256, b"y,,n=,r=abc");
    assert_eq!(code_of(sasl(Some(b"cert")).step(&downgraded, USER, None)), invalid);
    let bound_data = initial_response(SCRAM_SHA_256, b"p=tls-server-end-point,,n=,r=abc");
    assert_eq!(code_of(sasl(Some(b"cert")).step(&bound_data, USER, None)), invalid);
    let unbound_plus = initial_response(SCRAM_SHA_256_PLUS, b"n,,n=,r=abc");
    assert_eq!(code_of(sasl(Some(b"cert")).step(&unbound_plus, USER, None)), invalid);
}

#[test]
fn without_tls_a_client_that_could_bind_goes_on_unbound() {
    let first = initial_response(SCRAM_SHA_256, b"y,,n=,r=abc");
    let step = sasl(None).step(&first, USER, Some(credentials(PASSWORD)));
    assert!(matches!(step, Ok(SaslStep::Continue(_))), "{step:?}");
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
            let Conversation { initial, last, .. } = conversation;
            let binding = (conversation.bound || rng.random_bool(0.2)).then(|| BINDING.to_vec());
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
