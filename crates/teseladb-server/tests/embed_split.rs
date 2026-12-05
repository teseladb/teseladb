//! 026 T098 (FR-035): the vectors of an `autoEmbed` index follow its ranges without being embedded again. On a
//! node whose collection is sharded, the index built over the documents keeps answering with the vectors its
//! segments inherit after a split of the range and after a merge, and the node's embedding counter
//! (`teseladb_embed_passages_total`) does not rise. After a restart the node serves the segments of its file (011
//! FR-012), which carry their vectors in the `passages` sections of the segment format's version 2, and embeds
//! nothing. A node that joins builds no search index before it holds a replica of the collection with its data: it
//! then serves the segments that came with the range's snapshot (011 FR-013) and embeds only what was written after
//! their mark.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, batch, ok, until};
#[cfg(target_os = "linux")]
use embed::{
    MEMORY, create, found, ids, index_ready, insert, listed, load, model_ready, passages_embedded,
    search, settle, static_file, status, texts,
};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "ranges_search_with_the_vectors_they_inherit",
            ranges_search_with_the_vectors_they_inherit,
        )],
        &[("split", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// Inserts of [`PER_INSERT`] documents without text besides those of [`embed::TEXTS`].
#[cfg(target_os = "linux")]
const INSERTS: i32 = 10;
#[cfg(target_os = "linux")]
const PER_INSERT: i32 = 10;

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

/// The ranges of the sharded collections, as `config.chunks` lists them: `db.c` is the only one.
#[cfg(target_os = "linux")]
fn chunks(c: &mut Client) -> usize {
    let r = c.run("config", Document::new().with("find", "chunks").with("batchSize", 100));
    batch(&r, "firstBatch").len()
}

/// Runs `cmd` on `admin` until it answers `ok` (a range still splitting or merging answers
/// `ConflictingOperationInProgress`, which a client tries again).
#[cfg(target_os = "linux")]
fn admin(c: &mut Client, cmd: &Document) {
    until("the command", || ok(&c.run("admin", cmd.clone())).then_some(()));
}

/// Waits until `$vectorSearch` with «gato» over `whole` on `c`'s node gives `want`.
#[cfg(target_os = "linux")]
fn answers(c: &mut Client, want: &[i32]) {
    settle("the same answer", || {
        let r = search(c, "whole", "gato");
        ok(&r) && ids(&r) == want
    });
}

#[cfg(target_os = "linux")]
fn ranges_search_with_the_vectors_they_inherit() {
    let d = common::DataDir::new("embed-split");
    let mut n1 = start_self("split", &[], Some(&d.0), &[]);
    assert!(n1.wait_ready(common::READY));
    let mut c = Client::new(&n1);
    load(&mut c, &static_file());
    insert(&mut c, texts());
    for i in 0..INSERTS {
        let first = 100 + i * PER_INSERT;
        let docs =
            (first..first + PER_INSERT).map(|id| Document::new().with("_id", id).with("t", 7));
        insert(&mut c, docs.collect());
    }
    let shard =
        Document::new().with("shardCollection", "db.c").with("key", Document::new().with("_id", 1));
    admin(&mut c, &shard);
    let one = until("the collection's range", || Some(chunks(&mut c)).filter(|n| *n > 0));
    create(&mut c, "whole", 4);
    until("the index READY", || (status(&listed(&mut c, "whole")) == "READY").then_some(()));
    let want = found(&mut c, "whole", "gato");
    assert_eq!(want, [3, 1, 2, 4]);
    let embedded = passages_embedded(&n1, "whole");
    assert_eq!(embedded, 4, "one passage for each document with a known token");

    // A split: each half searches with the vectors it inherits, and nothing is embedded again.
    let split =
        Document::new().with("split", "db.c").with("middle", Document::new().with("_id", 3));
    admin(&mut c, &split);
    until("two ranges", || (chunks(&mut c) == one + 1).then_some(()));
    answers(&mut c, &want);
    assert_eq!(passages_embedded(&n1, "whole"), embedded, "a split embeds nothing");

    // A merge: the joined range searches with the vectors of both halves.
    let bounds = Value::Array(vec![
        Value::Document(Document::new().with("_id", Value::MinKey)),
        Value::Document(Document::new().with("_id", Value::MaxKey)),
    ]);
    admin(&mut c, &Document::new().with("mergeChunks", "db.c").with("bounds", bounds));
    until("one range", || (chunks(&mut c) == one).then_some(()));
    answers(&mut c, &want);
    assert_eq!(passages_embedded(&n1, "whole"), embedded, "a merge embeds nothing");

    // Split again, and restart: the node serves the segments of its file, whose vectors came with them, and its
    // counter, which starts at zero, stays there.
    admin(&mut c, &split);
    until("two ranges again", || (chunks(&mut c) == one + 1).then_some(()));
    answers(&mut c, &want);
    n1.terminate();
    n1.restart().unwrap();
    assert!(n1.wait_ready(common::READY));
    let mut c = Client::new(&n1);
    settle("the model READY again", || model_ready(&mut c));
    until("the index READY again", || index_ready(&mut c, "whole").then_some(()));
    answers(&mut c, &want);
    assert_eq!(passages_embedded(&n1, "whole"), 0, "the segments of the file embed nothing");

    // A new replica: the node that joins builds nothing until it holds a range with its data, then serves the
    // segments that came with the snapshot and embeds only the versions written after their mark.
    let d2 = common::DataDir::new("embed-split-join");
    let n2 = start_self("split", &[n1.peer_addr().to_string()], Some(&d2.0), &[]);
    assert!(n2.wait_ready(common::READY));
    let mut c2 = Client::new(&n2);
    settle("the model READY on the new node", || model_ready(&mut c2));
    until("the index READY on the new node", || index_ready(&mut c2, "whole").then_some(()));
    answers(&mut c2, &want);
    assert_eq!(passages_embedded(&n2, "whole"), 0, "a new replica embeds nothing it received");
    insert(&mut c, vec![Document::new().with("_id", 6).with("t", "perro")]);
    settle("the new document embedded on the new node", || {
        let r = search(&mut c2, "whole", "gato");
        ok(&r) && ids(&r).contains(&6)
    });
    assert_eq!(passages_embedded(&n2, "whole"), 1, "only the version after the snapshot's mark");
    assert!(n2.stop().success());
    assert!(n1.stop().success());
}
