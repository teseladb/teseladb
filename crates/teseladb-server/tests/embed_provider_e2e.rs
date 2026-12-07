//! 026 T174 (FR-065, FR-067, FR-068, FR-069), end to end on a node: an index of a provider's model gets the vectors
//! of its documents from the ranges' derived writes. The node's embedding leader sends each committed version's text
//! to the tenant's provider once, in document mode with the indexing key, and proposes the orders; the index reads
//! them back by version, so `$vectorSearch` with a text finds the documents in the order of their vectors. The
//! provider is a local fake over TLS with a test authority; no real provider is called and no key is printed.
//! An update embeds its new text once and a deletion retires the document's vectors without a request.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use common::{ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};

/// 026 FR-034 (T202): an index of a provider's model embeds the first element of an array that is a text and not
/// empty, as the reference search server 1.79.1 does; an array without one gets no vector.
#[test]
fn a_providers_index_embeds_the_first_text_of_an_array() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap());
    let index = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![field])));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "pets").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    until("the index ready", || search(&mut c, "cat"));
    let texts = Value::Array(vec!["cat".into(), "dog dog".into()]);
    let numbers_first = Value::Array(vec![Value::Int32(5), "".into(), "dog".into()]);
    let no_text = Value::Array(vec![Value::Int32(5), "".into()]);
    let documents = vec![
        Document::new().with("_id", 1).with("body", texts),
        Document::new().with("_id", 2).with("body", "car"),
        Document::new().with("_id", 3).with("body", numbers_first),
        Document::new().with("_id", 4).with("body", no_text),
    ];
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");
    until("the arrays' documents by their first texts", || {
        search(&mut c, "cat dog").filter(|ids| ids.len() == 3 && !ids.contains(&4))
    });
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(
        embedded,
        ["car", "cat", "dog"],
        "the first text of each array, none of the array without one"
    );
    node.stop();
}

#[test]
fn a_providers_index_finds_its_documents_by_the_vectors_of_derived_writes() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();

    // The index first, then the documents: each version written waits for its order.
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap());
    let index = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![field])));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "pets").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    until("the index ready", || search(&mut c, "cat"));
    let docs = [(1, "cat"), (2, "dog dog"), (3, "car")];
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");

    // A text about cats and dogs: the cat first, then the dog; the car shares nothing with it.
    until("the three documents by their vectors", || {
        search(&mut c, "cat cat dog").filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "dog dog"], "one document-mode text per version");

    // An update embeds its new text once; its first order retires the vectors of the version it replaced.
    let r = c.run(
        DB,
        Document::new().with("update", "pets").with(
            "updates",
            arr(vec![Document::new().with("q", Document::new().with("_id", 3)).with(
                "u",
                Document::new().with("$set", Document::new().with("body", "cat dog cat dog")),
            )]),
        ),
    );
    assert!(ok(&r), "{r:?}");
    // The fake's vectors are not normalized and the index ranks by dot product: 4 for the updated text, 2 for the
    // dog's, 1 for the cat's.
    until("the updated document by its new vector", || {
        search(&mut c, "cat dog").filter(|ids| ids == &[3, 2, 1])
    });
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "cat dog cat dog", "dog dog"], "the update embedded once");

    // A deletion retires the document's vectors without a request.
    let r = c.run(
        DB,
        Document::new().with("delete", "pets").with(
            "deletes",
            arr(vec![Document::new().with("q", Document::new().with("_id", 1)).with("limit", 1)]),
        ),
    );
    assert!(ok(&r), "{r:?}");
    until("the deleted document out of the index", || {
        search(&mut c, "cat cat dog").filter(|ids| ids.len() == 2 && !ids.contains(&1))
    });
    assert_eq!(documents_asked(&asked).len(), 4, "a deletion asks the provider nothing");

    // A field with `chunking` goes to the provider cut into passages of at most 16 tokens of three bytes each.
    let r = c.run(DB, Document::new().with("create", "notes"));
    assert!(ok(&r), "{r:?}");
    let chunked = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap())
        .with(
            "chunking",
            Document::new()
                .with("strategy", "fixed")
                .with("maxTokens", 16)
                .with("overlapTokens", 0),
        );
    let index = Document::new()
        .with("name", "ac")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![chunked])));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "notes").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    until("the chunked index ready", || search_in(&mut c, ("notes", "ac"), "cat"));
    let long = "cat dog car ".repeat(20);
    let note = Document::new().with("_id", 1).with("body", long.as_str());
    let before = documents_asked(&asked).len();
    let r = c.run(DB, Document::new().with("insert", "notes").with("documents", arr(vec![note])));
    assert!(ok(&r), "{r:?}");
    let passages = until("the note's passages", || {
        let asked_now = documents_asked(&asked);
        (asked_now.len() > before + 1).then(|| asked_now[before..].to_vec())
    });
    assert!(
        passages.iter().all(|p| p.len() <= 16 * 3 && long.contains(p.as_str())),
        "{passages:?}"
    );
    assert_eq!(passages.concat(), long, "the passages cover the text in order");

    let printed = format!("{:?}", asked.lock().unwrap());
    assert!(!printed.contains(&test_key(1)), "no key in what the provider kept");
    node.stop();
}

/// 026 T188 (`derived-writes.md`): an index created over documents a collection already holds builds over them, each
/// embedded once, beside a document written after the index; a new definition builds again.
#[test]
fn a_providers_index_embeds_the_documents_written_before_it_once() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();

    // The documents first, then the index, then one more document.
    let docs = [(1, "cat"), (2, "dog dog")];
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "toys").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");
    let index = Document::new()
        .with("name", "ab")
        .with("type", "vectorSearch")
        .with("definition", chunked_definition(64));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "toys").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    let car = Document::new().with("_id", 3).with("body", "car");
    let r = c.run(DB, Document::new().with("insert", "toys").with("documents", arr(vec![car])));
    assert!(ok(&r), "{r:?}");
    until("the documents written before the index by their vectors", || {
        search_in(&mut c, ("toys", "ab"), "cat cat dog")
            .filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    // Two more passes of the leader would embed a document twice if the build did not take it out of the queue.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "dog dog"], "each document embedded once");

    // A new definition builds the index again over the same documents, once each.
    let r = c.run(
        DB,
        Document::new()
            .with("updateSearchIndex", "toys")
            .with("name", "ab")
            .with("definition", chunked_definition(32)),
    );
    assert!(ok(&r), "{r:?}");
    let again = until("the build of the new definition", || {
        let asked_now = documents_asked(&asked);
        (asked_now.len() >= 6).then_some(asked_now)
    });
    until("the documents by the vectors of the new definition", || {
        search_in(&mut c, ("toys", "ab"), "cat cat dog")
            .filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "car", "cat", "cat", "dog dog", "dog dog"], "{again:?}");
    node.stop();
}
