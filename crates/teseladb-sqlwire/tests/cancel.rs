//! Cancellation with the key of the connection (025 FR-025, FR-069): compared in constant time, it cuts the
//! running statement as a `killOp` does.

mod support;

use support::{FakeEngine, Harness, KEY_BITS, USER, sqlstate_of};
use teseladb_sqlwire::cancel::CancelKey;
use teseladb_sqlwire::connection::Step;
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, TxStatus};

#[test]
fn the_key_is_made_of_the_64_bits_the_server_draws() {
    let key = CancelKey::from_random(KEY_BITS);
    assert_eq!(key.process_id, 0x0123_4567);
    assert_eq!(key.secret_key, 0x89ab_cdefu32.cast_signed());
    assert!(key.matches(0x0123_4567, 0x89ab_cdefu32.cast_signed()));
    assert!(!key.matches(0x0123_4567, 0));
    assert!(!key.matches(0, 0x89ab_cdefu32.cast_signed()));
}

#[test]
fn a_cancellation_on_a_new_connection_names_the_key_and_closes() {
    let mut h = Harness::new(FakeEngine::default());
    let mut bytes = Vec::new();
    Initial::Cancel { process_id: 1, secret_key: 2 }.write(&mut bytes);
    assert!(h.raw(&bytes).is_empty(), "the node answers nothing to a cancellation");
    assert_eq!(h.last_step, Step::Cancel(CancelKey { process_id: 1, secret_key: 2 }));
    assert!(h.raw(b"anything").is_empty());
    assert_eq!(h.last_step, Step::Close);
}

#[test]
fn a_cancelled_portal_ends_with_query_canceled_and_the_connection_goes_on() {
    let mut h = Harness::ready(FakeEngine::with_user(USER, "admin"));
    let first = h.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "SELECT n FROM t".into(),
            param_types: vec![],
        },
        Frontend::Bind {
            portal: "c".into(),
            statement: String::new(),
            param_formats: vec![],
            params: vec![],
            result_formats: vec![],
        },
        Frontend::Execute { portal: "c".into(), max_rows: 2 },
        Frontend::Flush,
    ]);
    assert_eq!(first.last(), Some(&Backend::PortalSuspended));
    // The server found this connection by the key of a cancellation and cut its statement.
    let key = h.conn.cancel_key();
    assert!(key.matches(key.process_id, key.secret_key));
    h.conn.cancel();
    let answer = h.send(&[Frontend::Execute { portal: "c".into(), max_rows: 2 }, Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("57014"), "{answer:?}");
    assert_eq!(answer[1], Backend::ReadyForQuery(TxStatus::Idle));
    let again = h.send(&[Frontend::Query("SELECT n FROM t".into())]);
    assert_eq!(
        again[again.len() - 2],
        Backend::CommandComplete("SELECT 5".into()),
        "the next statement runs whole"
    );
}
