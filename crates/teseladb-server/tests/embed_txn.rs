//! 026 T175 (FR-068, FR-070), end to end on a node: the documents a transaction writes are embedded once, at its
//! commit, and an aborted transaction embeds nothing. The provider is the local fake of `common/fake_provider.rs`.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::Duration;

use common::{Client, ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};

/// Time two passes of the embedding leader take at most on an idle node.
const LEADER_PASSES: Duration = Duration::from_millis(500);

fn lsid() -> Document {
    Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![7; 16] })
}

/// `cmd` as a statement of transaction `txn`, the first one when `start`.
fn in_txn(cmd: Document, txn: i64, start: bool) -> Document {
    let cmd = cmd.with("lsid", lsid()).with("txnNumber", Value::Int64(txn));
    let cmd = if start { cmd.with("startTransaction", true) } else { cmd };
    cmd.with("autocommit", false)
}

fn insert_in(c: &mut Client, txn: i64, start: bool, (id, body): (i32, &str)) {
    let doc = Document::new().with("_id", id).with("body", body);
    let cmd = Document::new().with("insert", "txn").with("documents", arr(vec![doc]));
    let r = c.run(DB, in_txn(cmd, txn, start));
    assert!(ok(&r), "{r:?}");
}

fn end(c: &mut Client, txn: i64, command: &str) {
    let r = c.run("admin", in_txn(Document::new().with(command, 1), txn, false));
    assert!(ok(&r), "{r:?}");
}

#[test]
fn a_transaction_embeds_its_documents_once_at_commit_and_an_abort_embeds_nothing() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();
    let r = c.run(DB, Document::new().with("create", "txn"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "txn", "at", chunked_definition(64));
    until("the index ready", || search_in(&mut c, ("txn", "at"), "cat"));

    insert_in(&mut c, 1, true, (1, "cat"));
    insert_in(&mut c, 1, false, (2, "dog dog"));
    std::thread::sleep(LEADER_PASSES);
    assert_eq!(documents_asked(&asked), Vec::<String>::new(), "nothing before the commit");
    end(&mut c, 1, "commitTransaction");
    until("the committed documents by their vectors", || {
        search_in(&mut c, ("txn", "at"), "cat cat dog").filter(|ids| ids == &[1, 2])
    });
    std::thread::sleep(LEADER_PASSES);
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["cat", "dog dog"], "each document of the transaction embedded once");

    insert_in(&mut c, 2, true, (3, "car"));
    end(&mut c, 2, "abortTransaction");
    std::thread::sleep(LEADER_PASSES);
    assert_eq!(
        documents_asked(&asked).len(),
        2,
        "an aborted transaction asks the provider nothing"
    );
    let found = search_in(&mut c, ("txn", "at"), "car").expect("the index answers");
    assert!(!found.contains(&3), "{found:?}");
    node.stop();
}
