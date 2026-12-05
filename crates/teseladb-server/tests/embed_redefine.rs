//! 026 T132 (FR-023, FR-031, FR-033) on a node in a process of its own: an `autoEmbed` index with `chunking` cuts a
//! long text into passages and embeds each one, a new version of the document retires every passage of the one
//! before, and a change of `chunking` builds the new index while the old one keeps answering, then serves the new one.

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
use common::{Client, until};
#[cfg(target_os = "linux")]
use embed::{MEMORY, MODEL, found, insert, listed, load, passages_embedded, static_file, status};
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
            "chunking_embeds_passages_and_a_new_chunking_builds_while_the_old_answers",
            chunking_embeds_passages_and_a_new_chunking_builds_while_the_old_answers,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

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

/// The definition of an `autoEmbed` index over `t` cut in `fixed` passages of `max` tokens without overlap.
#[cfg(target_os = "linux")]
fn chunked(max: i32) -> Document {
    let chunking =
        Document::new().with("strategy", "fixed").with("maxTokens", max).with("overlapTokens", 0);
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", 4)
        .with("chunking", chunking);
    Document::new().with("fields", Value::Array(vec![Value::Document(field)]))
}

/// `word ` `n` times.
#[cfg(target_os = "linux")]
fn repeat(word: &str, n: usize) -> String {
    format!("{word} ").repeat(n)
}

/// The `maxTokens` of the `chunking` of the listing `l`.
#[cfg(target_os = "linux")]
fn max_tokens(l: &Document) -> Option<i32> {
    let Some(Value::Document(def)) = l.get("latestDefinition") else { return None };
    let Some(Value::Array(fields)) = def.get("fields") else { return None };
    let Some(Value::Document(f)) = fields.first() else { return None };
    let Some(Value::Document(c)) = f.get("chunking") else { return None };
    match c.get("maxTokens") {
        Some(Value::Int32(n)) => Some(*n),
        _ => None,
    }
}

/// The `vectorSearchPassage` of the first result of `$vectorSearch` with text `q` over index `ix`.
#[cfg(target_os = "linux")]
fn best_passage(c: &mut Client, q: &str) -> Document {
    let spec = Document::new()
        .with("index", "ix")
        .with("path", "t")
        .with("query", Document::new().with("text", q))
        .with("numCandidates", 10)
        .with("limit", 1);
    let project = Document::new()
        .with("_id", 0)
        .with("p", Document::new().with("$meta", "vectorSearchPassage"));
    let pipeline = vec![
        Value::Document(Document::new().with("$vectorSearch", spec)),
        Value::Document(Document::new().with("$project", project)),
    ];
    let r = c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", Value::Array(pipeline))
            .with("cursor", Document::new())
            .with("maxTimeMS", 20_000),
    );
    match common::batch(&r, "firstBatch").first() {
        Some(Value::Document(d)) => match d.get("p") {
            Some(Value::Document(p)) => p.clone(),
            other => panic!("{other:?} in {r:?}"),
        },
        other => panic!("{other:?} in {r:?}"),
    }
}

#[cfg(target_os = "linux")]
fn chunking_embeds_passages_and_a_new_chunking_builds_while_the_old_answers() {
    let d = common::DataDir::new("embed-redefine");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // Document 1: 32 tokens of «gato», then 16 of «perro»: three passages of 16 tokens.
    let long = format!("{}{}", repeat("gato", 32), repeat("perro", 16));
    insert(
        &mut c,
        vec![
            Document::new().with("_id", 1).with("t", long.as_str()),
            Document::new().with("_id", 2).with("t", "perro blanco"),
            Document::new().with("_id", 3).with("t", "gato negro"),
        ],
    );
    let spec = Document::new()
        .with("name", "ix")
        .with("type", "vectorSearch")
        .with("definition", chunked(16));
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    until("the index READY", || (status(&listed(&mut c, "ix")) == "READY").then_some(()));
    // Five passages: three of document 1, one each of documents 2 and 3.
    assert_eq!(passages_embedded(&n, "ix"), 5);
    // Its «perro» passage puts document 1 first for «perro», once.
    let perro = found(&mut c, "ix", "perro");
    assert_eq!(perro.first(), Some(&1), "{perro:?}");
    assert_eq!(perro.iter().filter(|&&id| id == 1).count(), 1, "{perro:?}");
    // 026 T135: `{$meta: "vectorSearchPassage"}` gives that passage, its text read from the document.
    let start = 32 * "gato ".len();
    let want = Document::new()
        .with("ordinal", 2)
        .with("start", start as i32)
        .with("end", long.len() as i32)
        .with("text", &long[start..]);
    assert_eq!(best_passage(&mut c, "perro"), want);
    // And the passage columns of `vector_search()` in SQL carry it too.
    let q = "SELECT _id, passage_ordinal, passage_start, passage_end, passage_text \
             FROM vector_search('c', 'ix', 'perro', 1)";
    let r = c.run("db", Document::new().with("sql", q).with("maxTimeMS", 20_000));
    let row = match common::batch(&r, "firstBatch").first() {
        Some(Value::Document(row)) => row.clone(),
        other => panic!("{other:?} in {r:?}"),
    };
    let want = Document::new()
        .with("_id", Value::Int64(1))
        .with("passage_ordinal", Value::Int64(2))
        .with("passage_start", Value::Int64(start as i64))
        .with("passage_end", Value::Int64(long.len() as i64))
        .with("passage_text", &long[start..]);
    assert_eq!(row, want, "{r:?}");
    // A new version retires every passage of the old one: document 1 is now one «gato» passage.
    let r = c.run(
        "db",
        Document::new().with("update", "c").with(
            "updates",
            Value::Array(vec![Value::Document(
                Document::new()
                    .with("q", Document::new().with("_id", 1))
                    .with("u", Document::new().with("_id", 1).with("t", "gato")),
            )]),
        ),
    );
    assert_eq!(r.get("nModified"), Some(&Value::Int32(1)), "{r:?}");
    until("the old passages gone", || {
        let ids = found(&mut c, "ix", "perro");
        (ids.first() == Some(&2)).then_some(())
    });
    assert_eq!(passages_embedded(&n, "ix"), 6);
    // A new `chunking`: the old definition answers while the new one builds, then the new one is served.
    // Document 4: 16 tokens of «perro», then 24 of «gato».
    let mixed = format!("{}{}", repeat("perro", 16), repeat("gato", 24));
    insert(&mut c, vec![Document::new().with("_id", 4).with("t", mixed.as_str())]);
    until("document 4 found", || found(&mut c, "ix", "perro").contains(&4).then_some(()));
    let r = c.run(
        "db",
        Document::new()
            .with("updateSearchIndex", "c")
            .with("name", "ix")
            .with("definition", chunked(32)),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    until("the new definition READY", || {
        let l = listed(&mut c, "ix");
        assert_eq!(l.get("queryable"), Some(&Value::Boolean(true)), "{l:?}");
        let ids = found(&mut c, "ix", "perro");
        assert_eq!(ids.iter().filter(|&&id| id == 4).count(), 1, "{ids:?}");
        (status(&l) == "READY" && max_tokens(&l) == Some(32)).then_some(())
    });
    // Document 4 under the new `chunking`: its 16 «perro» share a passage of 32 tokens with 16 «gato», so «perro
    // blanco» comes first.
    let perro = found(&mut c, "ix", "perro");
    assert_eq!(perro.first(), Some(&2), "{perro:?}");
    assert!(n.stop().success());
}
