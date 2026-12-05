//! 026 T098 (FR-035): the vectors of an `autoEmbed` index follow its ranges without being embedded again. On a
//! node whose collection is sharded, the index built over the documents keeps answering with the vectors its
//! segments inherit after a split of the range and after a merge, and the node's embedding counter
//! (`teseladb_embed_passages_total`) does not rise. After a restart the node serves the segments of its file (011
//! FR-012), which carry their vectors in the `passages` sections of the segment format's version 2, and embeds
//! nothing. A node that joins builds no search index before it holds a replica of the collection with its data: it
//! then serves the segments that came with the range's snapshot (011 FR-013) and embeds only what was written after
//! their mark.

#[cfg(target_os = "linux")]
#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/fake_provider.rs"]
mod fake_provider;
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
        &[
            (
                "ranges_search_with_the_vectors_they_inherit",
                ranges_search_with_the_vectors_they_inherit,
            ),
            (
                "pending_vectors_follow_a_split_and_a_merge",
                pending_vectors_follow_a_split_and_a_merge,
            ),
        ],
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

/// 026 T177 (FR-044, FR-066): the documents of a provider's index whose vectors are still pending when their range
/// splits wait in the half that holds them, under its own embedding mark, and each text is embedded once; after a
/// merge with pending vectors on both halves the joined range goes on from the lower mark and embeds both.
#[cfg(target_os = "linux")]
mod pending {
    use std::time::Duration;

    use crate::common::{Client, ok, until};
    use crate::fake_provider::{self as fake, Asked, Mode, arr};
    use teseladb_bson::{Document, Value};
    use teseladb_server::node::NodeConfig;

    /// Documents left of the split point (`_id` below 4) and right of it, each with a text of its own.
    const BEFORE_SPLIT: [(i32, &str); 6] = [
        (1, "cat one"),
        (2, "dog two"),
        (3, "car three"),
        (4, "cat four"),
        (5, "dog five"),
        (6, "car six"),
    ];
    /// One document on each side of the split point, written while the provider fails, before the merge.
    const BEFORE_MERGE: [(i32, &str); 2] = [(0, "cat seven"), (7, "dog eight")];
    /// Time two passes of the embedding leader take at most on an idle node.
    const LEADER_PASSES: Duration = Duration::from_secs(2);

    /// The `_id`s a search with «cat» gives, waiting at most 10 s for the index's embedding mark.
    fn found_cat(c: &mut Client) -> Vec<i32> {
        let r = c.run(fake::DB, fake::search_command(("pets", "ae"), "cat", Some(10_000)));
        assert!(ok(&r), "the index embedded every version before the search's mark: {r:?}");
        fake::ids_of(&r)
    }

    /// The texts of the document requests the provider failed.
    fn failed(asked: &Asked) -> Vec<String> {
        let all = asked.lock().unwrap();
        all.iter()
            .filter(|(m, _)| m.starts_with("document "))
            .flat_map(|(_, t)| t.clone())
            .collect()
    }

    fn insert(c: &mut Client, docs: &[(i32, &str)]) {
        let docs =
            docs.iter().map(|(id, body)| Document::new().with("_id", *id).with("body", *body));
        let cmd = Document::new().with("insert", "pets").with("documents", arr(docs.collect()));
        let r = c.run(fake::DB, cmd);
        assert!(ok(&r), "{r:?}");
    }

    /// Waits until the provider embedded each of `texts`, then two passes more, and checks that each of them was
    /// embedded once.
    fn embedded_once(asked: &Asked, texts: &[&str]) {
        until("every pending text embedded", || {
            let done = fake::documents_asked(asked);
            texts.iter().all(|t| done.iter().any(|d| d == t)).then_some(())
        });
        std::thread::sleep(LEADER_PASSES);
        let done = fake::documents_asked(asked);
        for t in texts {
            let times = done.iter().filter(|d| d == t).count();
            assert_eq!(times, 1, "«{t}» embedded {times} times: {done:?}");
        }
    }

    pub fn pending_vectors_follow_a_split_and_a_merge() {
        let _log = fake::NodeLog;
        let start = || fake::start_shaped(|cfg| NodeConfig { cores: Some(1), ..cfg });
        let (node, mut c, asked, control) = fake::setup_with(start);
        let r = c.run(fake::DB, Document::new().with("create", "pets"));
        assert!(ok(&r), "{r:?}");
        let key = Document::new().with("_id", 1);
        let shard = Document::new().with("shardCollection", "shop.pets").with("key", key);
        super::admin(&mut c, &shard);
        let one =
            until("the collection's range", || Some(super::chunks(&mut c)).filter(|n| *n > 0));
        fake::create_index(&mut c, "pets", "ae", fake::chunked_definition(64));
        until("the index ready", || fake::search(&mut c, "cat"));

        // A split while every version waits for its vectors.
        fake::set_mode(&control, Mode::Fail { status: 503, message: "unavailable".into() });
        insert(&mut c, &BEFORE_SPLIT);
        until("the pending versions asked for", || {
            let asked = failed(&asked);
            BEFORE_SPLIT.iter().all(|(_, t)| asked.iter().any(|a| a == t)).then_some(())
        });
        let middle = Document::new().with("_id", 4);
        let split = Document::new().with("split", "shop.pets").with("middle", middle);
        super::admin(&mut c, &split);
        until("two ranges", || (super::chunks(&mut c) == one + 1).then_some(()));
        fake::set_mode(&control, Mode::Answer);
        let texts: Vec<&str> = BEFORE_SPLIT.iter().map(|(_, t)| *t).collect();
        embedded_once(&asked, &texts);
        let found = found_cat(&mut c);
        assert!(found.contains(&1) && found.contains(&4), "{found:?}");

        // A merge with a version waiting on each half.
        fake::set_mode(&control, Mode::Fail { status: 503, message: "unavailable".into() });
        insert(&mut c, &BEFORE_MERGE);
        until("the versions of both halves asked for", || {
            let asked = failed(&asked);
            BEFORE_MERGE.iter().all(|(_, t)| asked.iter().any(|a| a == t)).then_some(())
        });
        let bounds = Value::Array(vec![
            Value::Document(Document::new().with("_id", Value::MinKey)),
            Value::Document(Document::new().with("_id", Value::MaxKey)),
        ]);
        super::admin(
            &mut c,
            &Document::new().with("mergeChunks", "shop.pets").with("bounds", bounds),
        );
        until("one range", || (super::chunks(&mut c) == one).then_some(()));
        fake::set_mode(&control, Mode::Answer);
        let mut all = texts;
        all.extend(BEFORE_MERGE.iter().map(|(_, t)| *t));
        embedded_once(&asked, &all);
        let found = found_cat(&mut c);
        assert!(found.contains(&0), "the merged range embedded the left half's version: {found:?}");
        node.stop();
    }
}

#[cfg(target_os = "linux")]
use pending::pending_vectors_follow_a_split_and_a_merge;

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
