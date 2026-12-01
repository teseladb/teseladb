//! SASL authentication of the BI protocol against the stored credentials (025 FR-071): SCRAM-SHA-256 and
//! SCRAM-SHA-256-PLUS, the authentication database by option, and the same answer for a wrong password, a user
//! without SCRAM-SHA-256 credentials and a user that does not exist; 10 s at most to end.

mod support;

use support::{FakeEngine, Harness, PASSWORD, USER, sqlstate_of};
use teseladb_sqlwire::connection::{START_DEADLINE_MS, Step};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, TxStatus};

fn mechanisms(answer: &[Backend]) -> Vec<String> {
    match answer {
        [Backend::AuthenticationSasl(m)] => m.clone(),
        other => panic!("expected the offer of SASL, got {other:?}"),
    }
}

#[test]
fn the_right_password_authenticates_and_the_session_is_announced() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    let offer = h.startup(&[("user", USER), ("database", "shop"), ("application_name", "grafana")]);
    assert_eq!(
        mechanisms(&offer),
        ["SCRAM-SHA-256"],
        "without TLS the bound mechanism is not offered"
    );
    let answer = h.scram(PASSWORD, "SCRAM-SHA-256", None);
    assert!(matches!(answer[0], Backend::AuthenticationSaslFinal(_)));
    assert_eq!(answer[1], Backend::AuthenticationOk);
    let announced: Vec<(&str, &str)> = answer
        .iter()
        .filter_map(|m| match m {
            Backend::ParameterStatus { name, value } => Some((name.as_str(), value.as_str())),
            _ => None,
        })
        .collect();
    let names: Vec<&str> = announced.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names,
        [
            "server_version",
            "server_encoding",
            "client_encoding",
            "DateStyle",
            "TimeZone",
            "integer_datetimes",
            "standard_conforming_strings",
            "application_name"
        ]
    );
    assert!(announced.contains(&("client_encoding", "UTF8")));
    assert!(announced.contains(&("application_name", "grafana")));
    assert!(announced[0].1.starts_with("16.0 (TeselaDB 0.3.0)"));
    let key = h.conn.cancel_key();
    assert!(answer.contains(&Backend::BackendKeyData {
        process_id: key.process_id,
        secret_key: key.secret_key
    }));
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    assert!(h.conn.is_ready());
}

#[test]
fn over_tls_the_bound_mechanism_is_offered_and_verifies_with_the_certificate_hash() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    let mut ssl = Vec::new();
    Initial::SslRequest.write(&mut ssl);
    assert_eq!(h.raw(&ssl), b"S");
    assert_eq!(h.last_step, Step::StartTls);
    h.conn.tls_established(b"hash of the certificate".to_vec());
    let offer = h.startup(&[("user", USER)]);
    assert_eq!(mechanisms(&offer), ["SCRAM-SHA-256-PLUS", "SCRAM-SHA-256"]);
    let answer = h.scram(PASSWORD, "SCRAM-SHA-256-PLUS", Some(b"hash of the certificate"));
    assert_eq!(answer[1], Backend::AuthenticationOk);
}

#[test]
fn a_bound_exchange_with_another_certificate_fails() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.conn.tls_established(b"hash of the certificate".to_vec());
    h.startup(&[("user", USER)]);
    let answer = h.scram(PASSWORD, "SCRAM-SHA-256-PLUS", Some(b"a proxy's certificate"));
    assert_eq!(sqlstate_of(&answer[0]), Some("28P01"));
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn the_authentication_database_is_admin_or_the_one_the_options_name() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "sales"));
    h.startup(&[("user", USER)]);
    assert_eq!(sqlstate_of(&h.scram(PASSWORD, "SCRAM-SHA-256", None)[0]), Some("28P01"));
    let mut h = Harness::new(FakeEngine::with_user(USER, "sales"));
    h.startup(&[("user", USER), ("options", "-c auth_source=sales -c statement_timeout=5")]);
    assert_eq!(h.scram(PASSWORD, "SCRAM-SHA-256", None)[1], Backend::AuthenticationOk);
}

/// A wrong password, a user without SCRAM-SHA-256 credentials and a user that does not exist get the same steps
/// and the same final answer.
#[test]
fn every_failed_authentication_gets_the_same_answer() {
    let mut wrong = Harness::new(FakeEngine::with_user(USER, "admin"));
    wrong.startup(&[("user", USER)]);
    let wrong = wrong.scram("not the password", "SCRAM-SHA-256", None);
    let mut nobody = Harness::new(FakeEngine::with_user(USER, "admin"));
    nobody.startup(&[("user", "nobody")]);
    let nobody = nobody.scram(PASSWORD, "SCRAM-SHA-256", None);
    let mut without = Harness::new(FakeEngine::default());
    without.startup(&[("user", USER)]);
    let without = without.scram(PASSWORD, "SCRAM-SHA-256", None);
    assert_eq!(wrong, nobody);
    assert_eq!(wrong, without);
    assert_eq!(sqlstate_of(&wrong[0]), Some("28P01"));
}

#[test]
fn an_unknown_user_gets_a_salt_derived_from_its_name_so_it_looks_like_a_real_one() {
    let first_salt = |user: &str| {
        let mut h = Harness::new(FakeEngine::default());
        h.startup(&[("user", user)]);
        let mut initial = b"SCRAM-SHA-256\0".to_vec();
        let first = b"n,,n=,r=abc";
        initial.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
        initial.extend_from_slice(first);
        match h.send(&[Frontend::Password(initial)]).as_slice() {
            [Backend::AuthenticationSaslContinue(server_first)] => {
                String::from_utf8(server_first.clone()).unwrap()
            }
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(first_salt("eve"), first_salt("eve"));
    assert_ne!(first_salt("eve"), first_salt("bob"));
    assert!(first_salt("eve").contains(",i=15000"));
}

#[test]
fn the_start_and_the_authentication_have_ten_seconds() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.startup(&[("user", USER)]);
    assert_eq!(h.conn.check_deadline(START_DEADLINE_MS), Step::Continue);
    h.now = START_DEADLINE_MS + 1;
    let answer = h.scram(PASSWORD, "SCRAM-SHA-256", None);
    assert_eq!(sqlstate_of(&answer[0]), Some("08006"));
    assert_eq!(h.last_step, Step::Close);
    let mut idle = Harness::new(FakeEngine::default());
    assert_eq!(idle.conn.check_deadline(START_DEADLINE_MS + 1), Step::Close);
    assert_eq!(sqlstate_of(&support::read_all(&idle.conn.take_output())[0]), Some("08006"));
}

#[test]
fn a_node_that_requires_tls_refuses_a_start_in_clear() {
    let mut config = support::config();
    config.tls_required = true;
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.conn = teseladb_sqlwire::connection::Connection::new(config, 0);
    let answer = h.startup(&[("user", USER)]);
    assert_eq!(sqlstate_of(&answer[0]), Some("28000"));
    assert_eq!(h.last_step, Step::Close);
}

/// A node that requires TLS takes a start once the TLS handshake ended: the authentication is offered.
#[test]
fn a_node_that_requires_tls_takes_a_start_over_tls() {
    let mut config = support::config();
    config.tls_required = true;
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.conn = teseladb_sqlwire::connection::Connection::new(config, 0);
    h.conn.tls_established(b"certificate hash".to_vec());
    let offered = mechanisms(&h.startup(&[("user", USER)]));
    assert!(offered.iter().any(|m| m == "SCRAM-SHA-256"), "{offered:?}");
    assert_eq!(h.last_step, Step::Continue);
}

#[test]
fn a_start_without_user_and_a_mechanism_not_offered_are_refused() {
    let mut h = Harness::new(FakeEngine::default());
    assert_eq!(sqlstate_of(&h.startup(&[("database", "shop")])[0]), Some("28000"));
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.startup(&[("user", USER)]);
    let answer = h.scram(PASSWORD, "SCRAM-SHA-1", None);
    assert_eq!(sqlstate_of(&answer[0]), Some("08P01"));
    // Asking for the bound mechanism without TLS fails like a bad credential.
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.startup(&[("user", USER)]);
    assert_eq!(sqlstate_of(&h.scram(PASSWORD, "SCRAM-SHA-256-PLUS", Some(b"x"))[0]), Some("28P01"));
}

#[test]
fn gss_encryption_is_declined_and_the_start_goes_on() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    let mut gss = Vec::new();
    Initial::GssEncRequest.write(&mut gss);
    assert_eq!(h.raw(&gss), b"N");
    assert_eq!(h.last_step, Step::Continue);
    assert_eq!(mechanisms(&h.startup(&[("user", USER)])), ["SCRAM-SHA-256"]);
}

#[test]
fn a_large_message_before_authentication_closes_the_connection() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    h.startup(&[("user", USER)]);
    let answer = h.send(&[Frontend::Password(vec![b'x'; 20_000])]);
    assert_eq!(sqlstate_of(&answer[0]), Some("08P01"));
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn a_start_that_asks_for_a_later_minor_version_is_answered_with_3_0_and_goes_on() {
    let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
    let answer = h.initial(&Initial::StartupNewer {
        minor: 2,
        params: vec![("user".into(), USER.into()), ("_pq_.unknown_option".into(), "on".into())],
    });
    assert_eq!(
        answer[0],
        Backend::NegotiateProtocolVersion {
            newest_minor: 0,
            unrecognized: vec!["_pq_.unknown_option".into()],
        }
    );
    assert!(matches!(&answer[1], Backend::AuthenticationSasl(_)), "{answer:?}");
    assert_eq!(answer.len(), 2);
    // A 3.0 start without options of the protocol gets no negotiation.
    let mut plain = Harness::new(FakeEngine::with_user(USER, "admin"));
    let answer = plain.startup(&[("user", USER)]);
    assert!(matches!(answer.as_slice(), [Backend::AuthenticationSasl(_)]), "{answer:?}");
}

#[test]
fn the_application_name_of_the_start_is_announced_and_kept_by_the_session() {
    let params = [
        ("user".to_owned(), USER.to_owned()),
        ("application_name".to_owned(), "a tool".to_owned()),
    ];
    let started = teseladb_sqlwire::startup::StartupParams::from_params(&params).expect("a start");
    assert_eq!(started.application_name.as_deref(), Some("a tool"));
    // The session gets it as a `SET`, so `SHOW application_name` gives it back.
    assert_eq!(started.settings, vec![("application_name".to_owned(), "a tool".to_owned())]);
}
