//! 026 T176 (FR-042, FR-044), end to end on a node: a search waits for the embedding mark of the index it reads,
//! another index of the same ranges does not wait for it, and a wait past `maxTimeMS` fails with the error of a
//! search index behind its read (011). The provider is the local fake of `common/fake_provider.rs`, held so the
//! vectors of a new document do not come until the test lets them.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::{Duration, Instant};

use common::{Client, ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};

/// `MaxTimeMSExpired`.
const MAX_TIME_MS_EXPIRED: i32 = 50;
/// How long the test holds the provider's answer while a search waits.
const HELD_FOR: Duration = Duration::from_millis(800);
/// What a search that does not wait takes at most on an idle node.
const NO_WAIT: Duration = Duration::from_millis(600);

/// The definition of a plain vector index over `v`, in three dimensions.
fn plain_definition() -> Document {
    let field = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    Document::new().with("fields", arr(vec![field]))
}

/// The `_id`s the plain index gives for the vector `[1, 0, 0]`; `None` while it refuses the query.
fn plain_search(c: &mut Client) -> Option<Vec<i32>> {
    let query = Value::Array(vec![Value::Double(1.0), Value::Double(0.0), Value::Double(0.0)]);
    let stage = Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", "plain")
            .with("path", "v")
            .with("queryVector", query)
            .with("numCandidates", 10)
            .with("limit", 5),
    );
    let cmd = Document::new()
        .with("aggregate", "pets")
        .with("pipeline", arr(vec![stage]))
        .with("cursor", Document::new());
    let r = c.run(DB, cmd);
    ok(&r).then(|| ids_of(&r))
}

#[test]
fn a_search_waits_for_its_indexs_embedding_mark_and_no_other_index_does() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_controlled();
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    create_index(&mut c, "pets", "plain", plain_definition());
    // The query's text goes to the provider here once; the searches below take it from the cache.
    until("the provider's index ready", || search(&mut c, "cat"));
    until("the plain index ready", || plain_search(&mut c));

    set_mode(&control, Mode::Hold);
    let v = Value::Array(vec![Value::Double(1.0), Value::Double(0.0), Value::Double(0.0)]);
    let doc = Document::new().with("_id", 1).with("body", "cat").with("v", v);
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(vec![doc])));
    assert!(ok(&r), "{r:?}");

    let started = Instant::now();
    assert_eq!(plain_search(&mut c), Some(vec![1]), "the plain index has the document");
    assert!(started.elapsed() < NO_WAIT, "the plain index waited {:?}", started.elapsed());

    let r = c.run(DB, search_command(("pets", "ae"), "cat", Some(300)));
    assert!(!ok(&r), "a search past its maxTimeMS without the vectors: {r:?}");
    assert_eq!(r.get("code"), Some(&Value::Int32(MAX_TIME_MS_EXPIRED)), "{r:?}");

    let released = control.clone();
    let release = std::thread::spawn(move || {
        std::thread::sleep(HELD_FOR);
        set_mode(&released, Mode::Answer);
    });
    let started = Instant::now();
    let r = c.run(DB, search_command(("pets", "ae"), "cat", None));
    assert!(ok(&r), "{r:?}");
    assert_eq!(ids_of(&r), [1], "the search waited for the document's vectors");
    assert!(started.elapsed() >= HELD_FOR / 2, "it answered after {:?}", started.elapsed());
    release.join().unwrap();
    node.stop();
}
