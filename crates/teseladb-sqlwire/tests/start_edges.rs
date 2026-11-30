//! The start of a connection and its authentication in the cases the tools rarely send (025 FR-069, FR-071): TLS
//! that the node cannot take, damaged starts, messages out of their phase, the settings of `options`, and each
//! malformed SASL message.

mod support;

use support::{FakeEngine, Harness, PASSWORD, USER, sqlstate_of};
use teseladb_sqlwire::auth::{SCRAM_SHA_256, SCRAM_SHA_256_PLUS, SaslServer, SaslStep, failed};
use teseladb_sqlwire::connection::{Connection, Step};
use teseladb_sqlwire::errors::{Severity, SqlError, sqlstate};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial};
use teseladb_sqlwire::startup::{DEFAULT_AUTH_SOURCE, StartupParams};

fn params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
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

#[test]
fn a_request_of_tls_is_declined_when_the_node_has_no_tls_or_already_speaks_it() {
    let mut config = support::config();
    config.tls_available = false;
    let mut h = Harness::new(FakeEngine::default());
    h.conn = Connection::new(config, 0);
    let mut ssl = Vec::new();
    Initial::SslRequest.write(&mut ssl);
    assert_eq!(h.raw(&ssl), b"N");
    assert_eq!(h.last_step, Step::Continue);
    let mut h = Harness::new(FakeEngine::default());
    h.conn.tls_established(b"cert".to_vec());
    assert_eq!(h.raw(&ssl), b"N", "a second request inside TLS is declined");
}

#[test]
fn what_follows_a_request_of_tls_in_the_same_read_is_not_taken_in_clear() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    let mut bytes = Vec::new();
    Initial::SslRequest.write(&mut bytes);
    Initial::Startup { params: params(&[("user", USER)]) }.write(&mut bytes);
    assert_eq!(h.raw(&bytes), b"S", "the start sent in clear is dropped");
    assert_eq!(h.last_step, Step::StartTls);
    h.conn.tls_established(b"cert".to_vec());
    let offer = h.startup(&[("user", USER)]);
    assert!(matches!(offer.as_slice(), [Backend::AuthenticationSasl(m)] if m.len() == 2));
}

#[test]
fn a_damaged_start_closes_the_connection_and_nothing_more_is_read() {
    let mut h = Harness::new(FakeEngine::default());
    let answer = support::read_all(&h.raw(&[0, 0, 0, 4]));
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::PROTOCOL_VIOLATION));
    assert_eq!(h.last_step, Step::Close);
    assert!(h.raw(b"anything").is_empty());
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn a_client_encoding_other_than_utf8_ends_the_start_with_its_own_sqlstate() {
    let mut h = Harness::new(FakeEngine::default());
    let answer = h.startup(&[("user", USER), ("client_encoding", "LATIN1")]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::INVALID_PARAMETER_VALUE));
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn a_message_other_than_sasl_during_the_authentication_ends_the_connection() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.startup(&[("user", USER)]);
    let answer = h.send(&[Frontend::Query("SELECT 1".into())]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::PROTOCOL_VIOLATION));
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn a_password_after_the_authentication_ends_the_connection() {
    let mut h = Harness::ready(FakeEngine::with_user(USER, "admin"));
    let answer = h.send(&[Frontend::Password(b"again".to_vec())]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::PROTOCOL_VIOLATION));
    assert_eq!(h.last_step, Step::Close);
    assert!(!h.conn.is_ready());
}

#[test]
fn the_options_of_the_start_are_read_in_each_of_their_spellings() {
    let start = StartupParams::from_params(&params(&[
        ("user", USER),
        ("options", "--statement-timeout=5  -cwork_mem=1 -c search_path=a\\ b"),
        ("extra_float_digits", "3"),
        ("client_encoding", "UTF8"),
    ]))
    .expect("a valid start");
    assert_eq!(start.auth_source, DEFAULT_AUTH_SOURCE);
    assert_eq!(start.database, None);
    assert_eq!(start.application_name, None);
    assert_eq!(
        start.settings,
        params(&[
            ("statement_timeout", "5"),
            ("work_mem", "1"),
            ("search_path", "a b"),
            ("extra_float_digits", "3"),
        ])
    );
}

#[test]
fn an_option_that_is_not_a_setting_or_a_start_without_a_user_is_refused() {
    for options in ["foo", "-c", "-cname", "--name"] {
        let err = StartupParams::from_params(&params(&[("user", USER), ("options", options)]))
            .expect_err(options);
        assert_eq!((err.code, err.severity), (sqlstate::INVALID_AUTHORIZATION, Severity::Fatal));
    }
    let err = StartupParams::from_params(&params(&[("user", "")])).expect_err("empty user");
    assert_eq!(err.code, sqlstate::INVALID_AUTHORIZATION);
}

#[test]
fn a_start_without_an_application_name_announces_an_empty_one() {
    let start = StartupParams::from_params(&params(&[("user", USER)])).expect("valid");
    let status = start.parameter_status("0.3.0", "UTC");
    assert_eq!(
        status.last(),
        Some(&Backend::ParameterStatus { name: "application_name".into(), value: String::new() })
    );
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
    let step = sasl(None).step(&first, USER, Some(support::credentials(PASSWORD)));
    assert!(matches!(step, Ok(SaslStep::Continue(_))), "{step:?}");
}
