//! 026 T194 (FR-018, `contracts/derived-writes.md`): a backup carries the derived writes of an index of a provider's
//! model, and a restore into an empty cluster brings them back. The restored index answers `$vectorSearch` as the
//! node backed up did, and its build over the restored documents finds each version's vectors in its derived writes:
//! the provider gets no document's text again. The provider is a local fake over TLS with a test authority; no real
//! provider is called and no key is printed.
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
use teseladb_bson::Document;

/// Runs `teseladb admin --node <at> <args>`: its exit code and what it wrote.
fn admin(at: &str, args: &[&str]) -> (i32, String) {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    let said = format!("{}{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
    (code, said)
}

/// The three documents in the order of their vectors for a text about cats and dogs.
fn ranked(c: &mut Client) -> Option<Vec<i32>> {
    search(c, "cat cat dog").filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
}

#[test]
fn a_restored_providers_index_answers_without_asking_the_provider_again() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    until("the index ready", || search(&mut c, "cat"));
    let docs = [(1, "cat"), (2, "dog dog"), (3, "car")];
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");
    let want = until("the three documents by their vectors", || ranked(&mut c));
    let embedded = documents_asked(&asked).len();
    assert_eq!(embedded, 3, "one document-mode text per version");

    let out = common::DataDir::new("embed-provider-backup");
    let backup = out.0.join("backup");
    let at = node.admin_addr().expect("an administration port").to_string();
    let (code, said) = admin(&at, &["backup", "--at", "now", "--out", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    node.stop();

    // An empty cluster takes the backup: the provider's configuration with its keys, the index, the documents, the
    // segments and the derived writes.
    let fresh = start();
    let at = fresh.admin_addr().expect("an administration port").to_string();
    let (code, said) = admin(&at, &["restore", "--from", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    let mut c = Client::new(&fresh);
    let again = until("the restored index answers", || ranked(&mut c));
    assert_eq!(again, want);
    // Several passes of the embedding leader: the build over the restored documents would ask for them by now.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        documents_asked(&asked).len(),
        embedded,
        "the restore asked the provider for no document's vector: {:?}",
        documents_asked(&asked)
    );
    // A write after the restore is embedded, and only it.
    let car = Document::new().with("_id", 4).with("body", "cat cat dog");
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(vec![car])));
    assert!(ok(&r), "{r:?}");
    until("the new document first", || search(&mut c, "cat cat dog").filter(|ids| ids[0] == 4));
    assert_eq!(documents_asked(&asked).len(), embedded + 1);
    fresh.stop();
    let _ = std::fs::remove_dir_all(&out.0);
}
