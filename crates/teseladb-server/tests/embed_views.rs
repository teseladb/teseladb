//! 026 T096 (FR-036, 011 FR-021) on a node in a process of its own: an `autoEmbed` index on a view whose stages are
//! the ones a search index on a view admits (`$set` and `$match` with `$expr`) embeds the field the view computes, for
//! the documents written before the index and after it, and `$vectorSearch` with text on the view finds them by it;
//! a document the view's `$match` leaves out is never found.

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
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use embed::{MEMORY, MODEL, ids, load, static_file, status};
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
            "an_auto_embed_index_on_a_view_embeds_the_field_the_view_computes",
            an_auto_embed_index_on_a_view_embeds_the_field_the_view_computes,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// The view over `db.c`.
#[cfg(target_os = "linux")]
const VIEW: &str = "v";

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

/// The view's stages: `t` is the concatenation of `animal` and `color`, and only the documents with `shown` pass.
#[cfg(target_os = "linux")]
fn stages() -> Value {
    let concat = Document::new().with(
        "$concat",
        Value::Array(vec![Value::from("$animal"), Value::from(" "), Value::from("$color")]),
    );
    let set = Document::new().with("$set", Document::new().with("t", concat));
    let shown = Document::new().with(
        "$expr",
        Document::new()
            .with("$eq", Value::Array(vec![Value::from("$shown"), Value::Boolean(true)])),
    );
    let matched = Document::new().with("$match", shown);
    Value::Array(vec![Value::Document(set), Value::Document(matched)])
}

/// A document of `db.c` with `animal`, `color` and `shown`; no field `t`.
#[cfg(target_os = "linux")]
fn doc(id: i32, animal: &str, color: &str, shown: bool) -> Value {
    Value::Document(
        Document::new()
            .with("_id", id)
            .with("animal", animal)
            .with("color", color)
            .with("shown", shown),
    )
}

#[cfg(target_os = "linux")]
fn insert(c: &mut Client, docs: Vec<Value>) {
    let r = c.run("db", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(ok(&r), "{r:?}");
}

/// The listing of index `ix` of the view.
#[cfg(target_os = "linux")]
fn listed(c: &mut Client) -> Option<Document> {
    let r = c.run("db", Document::new().with("listSearchIndexes", VIEW));
    assert!(ok(&r), "{r:?}");
    common::batch(&r, "firstBatch").into_iter().find_map(|i| match i {
        Value::Document(d) if d.get("name") == Some(&Value::from("ix")) => Some(d),
        _ => None,
    })
}

/// The `_id`s and `t` of `$vectorSearch` with text `q` on the view.
#[cfg(target_os = "linux")]
fn searched(c: &mut Client, q: &str) -> (Vec<i32>, Vec<Value>) {
    let spec = Document::new()
        .with("index", "ix")
        .with("path", "t")
        .with("query", Document::new().with("text", q))
        .with("numCandidates", 100)
        .with("limit", 10);
    let r = c.run(
        "db",
        Document::new()
            .with("aggregate", VIEW)
            .with(
                "pipeline",
                Value::Array(vec![Value::Document(Document::new().with("$vectorSearch", spec))]),
            )
            .with("cursor", Document::new())
            .with("maxTimeMS", 20_000),
    );
    assert!(ok(&r), "{r:?}");
    let texts = common::batch(&r, "firstBatch")
        .iter()
        .map(|d| match d {
            Value::Document(d) => d.get("t").cloned().unwrap_or(Value::Null),
            other => panic!("{other:?}"),
        })
        .collect();
    (ids(&r), texts)
}

#[cfg(target_os = "linux")]
fn an_auto_embed_index_on_a_view_embeds_the_field_the_view_computes() {
    let d = common::DataDir::new("embed-views");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // Written before the index: «gato negro» and «perro blanco» pass the view, a hidden «gato» does not.
    insert(
        &mut c,
        vec![
            doc(1, "gato", "negro", true),
            doc(2, "perro", "blanco", true),
            doc(3, "gato", "", false),
        ],
    );
    let view = Document::new().with("create", VIEW).with("viewOn", "c").with("pipeline", stages());
    let r = c.run("db", view);
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", 4);
    let spec = Document::new().with("name", "ix").with("type", "vectorSearch").with(
        "definition",
        Document::new().with("fields", Value::Array(vec![Value::Document(field)])),
    );
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", VIEW)
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert!(ok(&r), "{r:?}");
    until("the index on the view READY", || {
        listed(&mut c).filter(|l| status(l) == "READY").map(|_| ())
    });
    // The computed field is what was embedded: «gato» finds the shown «gato negro» first, with the view's `t`.
    let (found, texts) = searched(&mut c, "gato");
    assert_eq!(found.first(), Some(&1), "{found:?}");
    assert_eq!(texts.first(), Some(&Value::from("gato negro")), "{texts:?}");
    assert!(!found.contains(&3), "the view leaves document 3 out: {found:?}");
    // Written after the index: embedded through the view too.
    insert(&mut c, vec![doc(4, "perro", "", true), doc(5, "perro", "negro", false)]);
    until("document 4 found by its computed field", || {
        let (found, _) = searched(&mut c, "perro");
        (found.first() == Some(&4)).then_some(())
    });
    let (found, _) = searched(&mut c, "perro");
    assert!(!found.contains(&5), "the view leaves document 5 out: {found:?}");
    assert!(n.stop().success());
}
