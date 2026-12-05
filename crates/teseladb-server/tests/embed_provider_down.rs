//! 026 T187 (FR-037, FR-069, FR-102), end to end on a node: with the provider down the index stays `READY` with its
//! lag and its last error in `$listSearchIndexes`, and a search waits up to its `maxTimeMS` (`readAt: "indexed"` in
//! `$vectorSearch` is T105's, with its own test); an error of the whole index that retrying does not mend turns it `FAILED` once it repeats for
//! `--embed-provider-fail-after`; a text the provider refuses leaves its document without a vector, with the reason,
//! and the index `READY`. `lastError` keeps the status code and at most 256 bytes of the provider's message, never a
//! key. The provider is the local fake of `common/fake_provider.rs`.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::Duration;

use common::{Client, batch, ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};

/// `MaxTimeMSExpired`.
const MAX_TIME_MS_EXPIRED: i32 = 50;
/// The `--embed-provider-fail-after` of these tests.
const FAIL_AFTER: Duration = Duration::from_secs(2);
/// Most bytes of the provider's message `lastError` keeps.
const MAX_ERROR_BYTES: usize = 256;

/// What `$listSearchIndexes` says of index `ae` of `pets`.
fn listed(c: &mut Client) -> Document {
    let stage = Document::new().with("$listSearchIndexes", Document::new().with("name", "ae"));
    let cmd = Document::new()
        .with("aggregate", "pets")
        .with("pipeline", arr(vec![stage]))
        .with("cursor", Document::new());
    let r = c.run(DB, cmd);
    assert!(ok(&r), "{r:?}");
    match batch(&r, "firstBatch").first() {
        Some(Value::Document(d)) => d.clone(),
        other => panic!("no index listed: {other:?}"),
    }
}

fn status(d: &Document) -> String {
    match d.get("status") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("no status: {other:?}"),
    }
}

fn embedding(d: &Document) -> Document {
    match d.get("embedding") {
        Some(Value::Document(e)) => e.clone(),
        other => panic!("no embedding document: {other:?}"),
    }
}

fn last_error(d: &Document) -> Option<String> {
    match embedding(d).get("lastError") {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

fn number(d: &Document, field: &str) -> i64 {
    match embedding(d).get(field) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("{field}: {other:?}"),
    }
}

/// A collection `pets` with index `ae` of the provider's model, ready, and the query «cat» in the cache.
fn ready_index(c: &mut Client) {
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(c, "pets", "ae", chunked_definition(64));
    until("the index ready", || search(c, "cat"));
}

fn insert(c: &mut Client, docs: &[(i32, &str)]) {
    let docs = docs.iter().map(|(id, body)| Document::new().with("_id", *id).with("body", *body));
    let cmd = Document::new().with("insert", "pets").with("documents", arr(docs.collect()));
    let r = c.run(DB, cmd);
    assert!(ok(&r), "{r:?}");
}

/// `lastError` says nothing of the request: no key, no header, no text sent.
fn keeps_no_secret(error: &str) {
    assert!(error.len() <= MAX_ERROR_BYTES, "{} bytes", error.len());
    for secret in [test_key(1), test_key(2)] {
        assert!(!error.contains(&secret), "a key in lastError");
    }
    assert!(!error.to_ascii_lowercase().contains("bearer"), "{error}");
}

#[test]
fn a_provider_down_leaves_the_index_ready_with_its_lag_and_its_error() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_controlled();
    ready_index(&mut c);
    let message = "overloaded ".repeat(60);
    set_mode(&control, Mode::Fail { status: 503, message });
    insert(&mut c, &[(1, "cat")]);

    let error = until("the provider's error listed", || last_error(&listed(&mut c)));
    assert!(error.contains("503"), "{error}");
    keeps_no_secret(&error);
    let d = listed(&mut c);
    assert_eq!(status(&d), "READY", "{d:?}");

    let r = c.run(DB, search_command(("pets", "ae"), "cat", Some(300)));
    assert_eq!(r.get("code"), Some(&Value::Int32(MAX_TIME_MS_EXPIRED)), "{r:?}");
    let lag = number(&listed(&mut c), "lagMillis");
    assert!(lag > 0, "the lag of a document waiting for its vectors: {lag}");

    set_mode(&control, Mode::Answer);
    let r = c.run(DB, search_command(("pets", "ae"), "cat", None));
    assert_eq!(ids_of(&r), [1], "{r:?}");
    assert_eq!(status(&listed(&mut c)), "READY");
    node.stop();
}

#[test]
fn an_error_of_the_whole_index_that_lasts_turns_it_failed() {
    let _log = NodeLog;
    teseladb_server::embed_driver::set_fail_after(FAIL_AFTER);
    let (node, mut c, _asked, control) = setup_controlled();
    ready_index(&mut c);
    set_mode(&control, Mode::Fail { status: 401, message: "the key is not valid".into() });
    insert(&mut c, &[(1, "cat")]);
    let error = until("the provider's error listed", || last_error(&listed(&mut c)));
    assert!(error.contains("401"), "{error}");
    keeps_no_secret(&error);
    until("the index FAILED", || (status(&listed(&mut c)) == "FAILED").then_some(()));
    node.stop();
}

#[test]
fn a_refused_text_leaves_its_document_without_a_vector_and_the_index_ready() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_controlled();
    ready_index(&mut c);
    set_mode(&control, Mode::Reject { word: "bad".into() });
    insert(&mut c, &[(2, "bad dog"), (3, "dog")]);
    until("the refused text counted", || {
        (number(&listed(&mut c), "failedDocuments") >= 1).then_some(())
    });
    let d = listed(&mut c);
    assert_eq!(status(&d), "READY", "{d:?}");
    let error = last_error(&d).expect("the reason listed");
    assert!(error.contains("400"), "{error}");
    keeps_no_secret(&error);
    let r = c.run(DB, search_command(("pets", "ae"), "dog", Some(10_000)));
    assert!(ok(&r), "the refused version does not hold the search back: {r:?}");
    assert!(ids_of(&r).contains(&3), "{r:?}");
    node.stop();
}
