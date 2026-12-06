//! 026 T105 (FR-043, D-221), end to end on a node: with `readAt: "indexed"` a `$vectorSearch` over a provider's index
//! whose provider holds the vectors of a new document reads, with no wait, at the mark its index already embedded:
//! the new document is neither found nor seen by a `$lookup` of the same pipeline. In a causal session the option
//! prevails over `afterClusterTime` and the reply's `operationTime` is that mark. It is refused with 263 inside a
//! transaction and with `BadValue` beside `readConcern` `linearizable` or `snapshot`; `$search` and `$searchMeta` take
//! it too. The provider is the local fake of `common/fake_provider.rs`.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::{Duration, Instant};

use common::{batch, ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};
use teseladb_wire::error::{BAD_VALUE, OPERATION_NOT_SUPPORTED_IN_TRANSACTION};

/// What a search that does not wait takes at most on an idle node.
const NO_WAIT: Duration = Duration::from_millis(600);
/// The `maxTimeMS` of the searches that must not wait: past it a search behind its read fails.
const SHORT_MS: i32 = 300;

/// `$vectorSearch` of «cat» on `ae` with `readAt: "indexed"`, then a `$lookup` of every document of `pets`.
fn indexed_pipeline() -> Value {
    let search = Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", "ae")
            .with("path", "body")
            .with("query", Document::new().with("text", "cat"))
            .with("numCandidates", 10)
            .with("limit", 5)
            .with("readAt", "indexed"),
    );
    let lookup = Document::new().with(
        "$lookup",
        Document::new()
            .with("from", "pets")
            .with("pipeline", Value::Array(Vec::new()))
            .with("as", "all"),
    );
    arr(vec![search, lookup])
}

fn aggregate(pipeline: Value) -> Document {
    Document::new()
        .with("aggregate", "pets")
        .with("pipeline", pipeline)
        .with("cursor", Document::new())
        .with("maxTimeMS", SHORT_MS)
}

fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

fn timestamp(r: &Document, field: &str) -> (u32, u32) {
    match r.get(field) {
        Some(Value::Timestamp { time, increment }) => (*time, *increment),
        other => panic!("{field}: {other:?} in {r:?}"),
    }
}

/// The `_id`s of the documents each result's `$lookup` saw.
fn looked_up(r: &Document) -> Vec<Vec<i32>> {
    batch(r, "firstBatch")
        .iter()
        .map(|d| {
            let Value::Document(d) = d else { panic!("{d:?}") };
            let Some(Value::Array(all)) = d.get("all") else { panic!("{d:?}") };
            all.iter()
                .map(|x| match x {
                    Value::Document(x) => match x.get("_id") {
                        Some(Value::Int32(i)) => *i,
                        other => panic!("{other:?}"),
                    },
                    other => panic!("{other:?}"),
                })
                .collect()
        })
        .collect()
}

fn session() -> Document {
    Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![7; 16] })
}

#[test]
fn indexed_reads_the_embedded_snapshot_without_waiting() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_controlled();
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    let text = Document::new().with("name", "text").with(
        "definition",
        Document::new().with("mappings", Document::new().with("dynamic", true)),
    );
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "pets").with("indexes", arr(vec![text])),
    );
    assert!(ok(&r), "{r:?}");
    let one = Document::new().with("_id", 1).with("body", "cat");
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(vec![one])));
    assert!(ok(&r), "{r:?}");
    until("document 1 found", || search(&mut c, "cat").filter(|ids| ids == &[1]));

    // The provider holds the vectors of document 2.
    set_mode(&control, Mode::Hold);
    let two = Document::new().with("_id", 2).with("body", "cat cat");
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(vec![two])));
    assert!(ok(&r), "{r:?}");
    let written = timestamp(&r, "operationTime");

    // Without waiting, at the embedded mark: document 2 is neither found nor seen by the `$lookup`.
    let started = Instant::now();
    let r = c.run(DB, aggregate(indexed_pipeline()));
    assert!(ok(&r), "{r:?}");
    assert!(started.elapsed() < NO_WAIT, "it waited {:?}", started.elapsed());
    assert_eq!(ids_of(&r), vec![1], "{r:?}");
    assert_eq!(looked_up(&r), vec![vec![1]], "the `$lookup` reads the same snapshot: {r:?}");

    // In a causal session it prevails over `afterClusterTime`, and `operationTime` is the mark it read.
    let (time, increment) = written;
    let causal = aggregate(indexed_pipeline()).with("lsid", session()).with(
        "readConcern",
        Document::new().with("afterClusterTime", Value::Timestamp { time, increment }),
    );
    let r = c.run(DB, causal);
    assert!(ok(&r), "{r:?}");
    assert_eq!(ids_of(&r), vec![1], "{r:?}");
    assert!(timestamp(&r, "operationTime") < written, "the mark read, before document 2: {r:?}");

    // Refused inside a transaction and with `linearizable` or `snapshot`.
    let txn = aggregate(indexed_pipeline())
        .with("lsid", session())
        .with("txnNumber", Value::Int64(1))
        .with("startTransaction", true)
        .with("autocommit", false);
    let r = c.run(DB, txn);
    assert_eq!(code(&r), Some(OPERATION_NOT_SUPPORTED_IN_TRANSACTION.code), "{r:?}");
    for level in ["linearizable", "snapshot"] {
        let cmd =
            aggregate(indexed_pipeline()).with("readConcern", Document::new().with("level", level));
        let r = c.run(DB, cmd);
        assert_eq!(code(&r), Some(BAD_VALUE.code), "{level}: {r:?}");
    }

    // `$search` and `$searchMeta` take it too.
    let operator =
        Document::new().with("text", Document::new().with("query", "cat").with("path", "body"));
    for stage in ["$search", "$searchMeta"] {
        let spec = operator.clone().with("index", "text").with("readAt", "indexed");
        let r = c.run(DB, aggregate(arr(vec![Document::new().with(stage, spec)])));
        assert!(ok(&r), "{stage}: {r:?}");
    }

    // Once the provider answers, a search without the option finds both.
    set_mode(&control, Mode::Answer);
    until("document 2 found", || search(&mut c, "cat").filter(|ids| ids.len() == 2));
    node.stop();
}
