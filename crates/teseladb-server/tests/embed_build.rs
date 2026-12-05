//! 026 T094 and the level-1 path end to end (FR-028, FR-031, FR-032, FR-038, FR-039) on a node in a process of its
//! own: a small static model written by the model file's writer is loaded with `loadEmbeddingModel`; an `autoEmbed`
//! index created over a collection that already has documents goes through the states of 011 FR-008 while the
//! builder embeds them at a mark, shows its embedding in `$listSearchIndexes`, and `$vectorSearch` with a text finds
//! the documents in the order of their vectors, also in a Matryoshka dimension. A write after the build is embedded as
//! it is applied, and after a restart the node builds the index again from its copy of the model.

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
use common::{Client, batch, until};
#[cfg(target_os = "linux")]
use embed::{
    MEMORY, MODEL, create, found, insert, listed, load, long, static_file, status, texts, top_two,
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
            "an_auto_embed_index_is_built_over_the_collection_and_found_by_text",
            an_auto_embed_index_is_built_over_the_collection_and_found_by_text,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// Documents of the collection besides the five of [`embed::TEXTS`], so that the build takes several windows.
#[cfg(target_os = "linux")]
const FILLER: i32 = 3000;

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

#[cfg(target_os = "linux")]
fn an_auto_embed_index_is_built_over_the_collection_and_found_by_text() {
    let d = common::DataDir::new("embed-build");
    let mut n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // The collection has its documents before the index exists.
    insert(&mut c, texts());
    for chunk in (100..100 + FILLER).collect::<Vec<_>>().chunks(500) {
        insert(
            &mut c,
            chunk.iter().map(|&i| Document::new().with("_id", i).with("t", 7)).collect(),
        );
    }
    create(&mut c, "whole", 4);
    // 011 FR-008: PENDING or BUILDING (not queryable) until the builder has embedded the collection, then READY.
    let mut seen = Vec::new();
    let ready = until("the index READY", || {
        let l = listed(&mut c, "whole");
        let s = status(&l);
        if seen.last() != Some(&s) {
            seen.push(s.clone());
        }
        if s != "READY" {
            assert_eq!(l.get("queryable"), Some(&Value::Boolean(false)), "{l:?}");
        }
        (s == "READY").then_some(l)
    });
    let order = ["PENDING", "BUILDING", "READY"];
    let ranks: Vec<usize> =
        seen.iter().map(|s| order.iter().position(|o| o == s).expect("a state of 011")).collect();
    assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    // Its embedding in the listing: the model, and the document whose text gives no vector.
    let Some(Value::Document(e)) = ready.get("embedding") else { panic!("{ready:?}") };
    assert_eq!(e.get("model"), Some(&Value::from(MODEL)), "{e:?}");
    assert_eq!(e.get("level"), Some(&Value::Int32(1)), "{e:?}");
    assert_eq!(long(e, "failedDocuments"), 1, "{e:?}");
    assert!(
        long(e, "lagDocuments") >= i64::from(FILLER),
        "the build applied the collection: {e:?}"
    );
    // By the cosine of the normalized sums (dotProduct over unit vectors): «gato» is [0.6, 0.8, 0, 0].
    assert_eq!(found(&mut c, "whole", "gato"), [3, 1, 2, 4]);
    // «perro» is [0, 0, 1, 0]: «gato negro» and «gato» both score 0 against it.
    let perro = found(&mut c, "whole", "Perro");
    assert_eq!((&perro[..2], top_two(&perro[2..])), (&[4, 2][..], [1, 3]), "{perro:?}");
    // A Matryoshka index: the first two components normalized again. «gato» and «gato negro» are the same vector
    // there, and «perro» has none.
    create(&mut c, "short", 2);
    until("the short index READY", || (status(&listed(&mut c, "short")) == "READY").then_some(()));
    let short = found(&mut c, "short", "gato");
    assert_eq!(short.len(), 3, "{short:?}");
    assert_eq!((top_two(&short), short[2]), ([1, 3], 2));
    // A write after the build is embedded as it is applied, and read by the next query.
    insert(&mut c, vec![Document::new().with("_id", 6).with("t", "gato gato")]);
    // «gato gato» has the vector of «gato»: the two share the first place.
    assert_eq!(top_two(&found(&mut c, "whole", "gato")), [3, 6]);
    // 026 FR-057: `chunks()` in SQL counts with the tokenizer of the model it names (40 tokens in windows of 16); the
    // default model has no table in this binary yet (T061), and a name the catalog lacks is not found.
    let sql = |c: &mut Client, model: &str| {
        let q =
            format!("SELECT count(*) AS n FROM chunks(repeat('gato ', 40), 'fixed', 16, 0{model})");
        c.run("db", Document::new().with("sql", q).with("maxTimeMS", 20_000))
    };
    let r = sql(&mut c, &format!(", '{MODEL}'"));
    let row = batch(&r, "firstBatch");
    let Some(Value::Document(row)) = row.first() else { panic!("{r:?}") };
    assert_eq!(long(row, "n"), 3, "{r:?}");
    let code = |r: &Document| r.get("code").cloned();
    let r = sql(&mut c, "");
    let not_ready = teseladb_wire::error::EMBEDDING_MODEL_NOT_READY.code;
    assert_eq!(code(&r), Some(Value::Int32(not_ready)), "{r:?}");
    let r = sql(&mut c, ", 'acme/none'");
    let not_found = teseladb_wire::error::EMBEDDING_MODEL_NOT_FOUND.code;
    assert_eq!(code(&r), Some(Value::Int32(not_found)), "{r:?}");
    // After a restart the node makes its copy of the model again from the data directory and builds the index again.
    n.terminate();
    n.restart().unwrap();
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    until("the index READY again", || (status(&listed(&mut c, "whole")) == "READY").then_some(()));
    let again = found(&mut c, "whole", "gato");
    assert_eq!((top_two(&again), &again[2..]), ([3, 6], &[1, 2, 4][..]));
    assert!(n.stop().success());
}
