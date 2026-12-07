//! 026 T132 (FR-023, FR-031, FR-033) on a node in a process of its own: an `autoEmbed` index with `chunking` cuts a
//! long text into passages and embeds each one, a new version of the document retires every passage of the one
//! before, and a change of `chunking` builds the new index while the old one keeps answering, then serves the new one.
//!
//! 026 T095 (FR-033): a change of `model`, `numDimensions` or `quantization` builds the new index while the old one
//! answers, a query's text embedding with the model and dimensions of the segments it reads, replaces it at the end,
//! and only then lets go of the pin of the model before, which cannot be dropped until then. On three nodes the pin
//! goes only once every node that serves the index built the new definition: a node that finishes late keeps the
//! model before (`contracts/model-catalog.md`, «Modelo que fija un índice»).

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
use embed::{
    MEMORY, MODEL, ROWS, found, insert, listed, listing, load, load_of, passages_embedded,
    static_file, static_file_of, status,
};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{DROP_EMBEDDING_MODEL, MODELS_DB};
#[cfg(target_os = "linux")]
use teseladb_wire::error::EMBEDDING_MODEL_IN_USE;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "chunking_embeds_passages_and_a_new_chunking_builds_while_the_old_answers",
                chunking_embeds_passages_and_a_new_chunking_builds_while_the_old_answers,
            ),
            (
                "the_search_vector_search_operator_gives_the_best_passage",
                the_search_vector_search_operator_gives_the_best_passage,
            ),
            (
                "a_new_model_dimensions_or_quantization_builds_while_the_old_answers",
                a_new_model_dimensions_or_quantization_builds_while_the_old_answers,
            ),
            (
                "the_model_before_stays_pinned_until_every_node_built_the_new_definition",
                the_model_before_stays_pinned_until_every_node_built_the_new_definition,
            ),
        ],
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

/// 026 FR-041 (`contracts/chunking.md`): on a `search` index whose `autoEmbed` field has `chunking`, the
/// `vectorSearch` operator of `$search` finds a document by its best passage, and `{$meta: "vectorSearchPassage"}`
/// after it gives that passage with its text, as after `$vectorSearch`.
#[cfg(target_os = "linux")]
fn the_search_vector_search_operator_gives_the_best_passage() {
    let d = common::DataDir::new("embed-search-passage");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let long = format!("{}{}", repeat("gato", 32), repeat("perro", 16));
    insert(
        &mut c,
        vec![
            Document::new().with("_id", 1).with("t", long.as_str()),
            Document::new().with("_id", 3).with("t", "gato negro"),
        ],
    );
    let Some(Value::Array(fields)) = chunked(16).get("fields").cloned() else { panic!() };
    let Some(Value::Document(mut field)) = fields.into_iter().next() else { panic!() };
    field.remove("path");
    let mappings =
        Document::new().with("dynamic", false).with("fields", Document::new().with("t", field));
    let spec = Document::new()
        .with("name", "ix")
        .with("type", "search")
        .with("definition", Document::new().with("mappings", mappings));
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    until("the index READY", || (status(&listed(&mut c, "ix")) == "READY").then_some(()));
    let op = Document::new()
        .with("path", "t")
        .with("query", "perro")
        .with("numCandidates", 10)
        .with("limit", 1);
    let project = Document::new()
        .with("_id", 1)
        .with("p", Document::new().with("$meta", "vectorSearchPassage"));
    let pipeline = vec![
        Value::Document(
            Document::new()
                .with("$search", Document::new().with("index", "ix").with("vectorSearch", op)),
        ),
        Value::Document(Document::new().with("$project", project)),
    ];
    let start = 32 * "gato ".len();
    let want = Document::new().with("_id", 1).with(
        "p",
        Document::new()
            .with("ordinal", 2)
            .with("start", start as i32)
            .with("end", long.len() as i32)
            .with("text", &long[start..]),
    );
    until("document 1 found by its «perro» passage", || {
        let r = c.run(
            "db",
            Document::new()
                .with("aggregate", "c")
                .with("pipeline", Value::Array(pipeline.clone()))
                .with("cursor", Document::new())
                .with("maxTimeMS", 20_000),
        );
        assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
        match common::batch(&r, "firstBatch").first() {
            Some(Value::Document(got)) => (got == &want).then_some(()),
            _ => None,
        }
    });
    assert!(n.stop().success());
}

/// The second model: the rows of `gato` and `perro` of [`MODEL`] swapped, so that a query embedded with one model and
/// searched in segments of the other does not find «gato» first.
#[cfg(target_os = "linux")]
const OTHER: &str = "acme/static-other";

/// Filler documents, so that a build takes long enough to be seen. Their text has no word the models know, so they
/// have no vector and the search finds only the documents of [`embed::TEXTS`].
#[cfg(target_os = "linux")]
const FILLER: i32 = 20_000;

/// The definition of an `autoEmbed` index over `t` of `model`, `dims` dimensions and `quantization`.
#[cfg(target_os = "linux")]
fn defined(model: &str, dims: i32, quantization: &str) -> Document {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", model)
        .with("modality", "text")
        .with("numDimensions", dims)
        .with("quantization", quantization);
    Document::new().with("fields", Value::Array(vec![Value::Document(field)]))
}

/// The first field of the latest definition of the listing `l`.
#[cfg(target_os = "linux")]
fn latest_field(l: &Document) -> Document {
    let Some(Value::Document(def)) = l.get("latestDefinition") else { panic!("{l:?}") };
    let Some(Value::Array(fields)) = def.get("fields") else { panic!("{l:?}") };
    match fields.first() {
        Some(Value::Document(f)) => f.clone(),
        other => panic!("{other:?} in {l:?}"),
    }
}

/// Whether index `ix` is `READY` with the definition `want` (model, dimensions, quantization); `false` on a node that
/// does not list it yet, one that has just started or joined.
#[cfg(target_os = "linux")]
fn ready_with(c: &mut Client, want: &Document) -> bool {
    let Some(l) = listing(c, "ix") else { return false };
    let f = latest_field(&l);
    let same = ["model", "numDimensions", "quantization"].iter().all(|k| f.get(k) == want.get(k));
    status(&l) == "READY" && same
}

/// What `dropEmbeddingModel` of `name` answers.
#[cfg(target_os = "linux")]
fn drop_model(c: &mut Client, name: &str) -> Document {
    c.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, name))
}

#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// Changes index `ix` to `definition` and, until the change is served, checks on each query that «gato» still finds a
/// document with «gato» first: the old index answers, its query embedded with its own model and dimensions.
#[cfg(target_os = "linux")]
fn redefine_while_answering(c: &mut Client, definition: &Document) {
    let r = c.run(
        "db",
        Document::new()
            .with("updateSearchIndex", "c")
            .with("name", "ix")
            .with("definition", definition.clone()),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let Some(Value::Array(fields)) = definition.get("fields") else { panic!("{definition:?}") };
    let Some(Value::Document(want)) = fields.first() else { panic!("{definition:?}") };
    until("the new definition READY", || {
        let ids = found(c, "ix", "gato");
        assert!(
            matches!(ids.first(), Some(1 | 3)),
            "«gato» first while the change builds: {ids:?}"
        );
        ready_with(c, want).then_some(())
    });
}

#[cfg(target_os = "linux")]
fn a_new_model_dimensions_or_quantization_builds_while_the_old_answers() {
    let d = common::DataDir::new("embed-redefine-model");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let swapped = [ROWS[0], ROWS[3], ROWS[2], ROWS[1], ROWS[4]];
    load_of(&mut c, OTHER, &static_file_of(OTHER, &swapped));
    insert(&mut c, embed::texts());
    for start in (0..FILLER).step_by(1000) {
        let docs = (start..start + 1000)
            .map(|i| Document::new().with("_id", 100 + i).with("t", "xyz qwe rty"))
            .collect();
        insert(&mut c, docs);
    }
    let spec = Document::new()
        .with("name", "ix")
        .with("type", "vectorSearch")
        .with("definition", defined(MODEL, 4, "float"));
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    until("the index READY", || (status(&listed(&mut c, "ix")) == "READY").then_some(()));
    assert!(matches!(found(&mut c, "ix", "gato").first(), Some(1 | 3)));

    // Fewer dimensions, then another quantization: the old index answers while each builds, and the model stays
    // pinned.
    redefine_while_answering(&mut c, &defined(MODEL, 2, "float"));
    redefine_while_answering(&mut c, &defined(MODEL, 2, "scalar"));
    let r = drop_model(&mut c, MODEL);
    assert_eq!(code(&r), Some(EMBEDDING_MODEL_IN_USE.code), "the index still uses it: {r:?}");

    // Another model, with its own dimensions: the model before stays pinned while its index answers.
    let to_other = defined(OTHER, 4, "float");
    let r = c.run(
        "db",
        Document::new()
            .with("updateSearchIndex", "c")
            .with("name", "ix")
            .with("definition", to_other.clone()),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let dropped = drop_model(&mut c, MODEL);
    let Some(Value::Array(fields)) = to_other.get("fields") else { panic!() };
    let Some(Value::Document(want)) = fields.first() else { panic!() };
    assert!(
        code(&dropped) == Some(EMBEDDING_MODEL_IN_USE.code) || ready_with(&mut c, want),
        "the model before dropped while its index still answered: {dropped:?}"
    );
    until("the new model READY", || {
        let ids = found(&mut c, "ix", "gato");
        assert!(
            matches!(ids.first(), Some(1 | 3)),
            "«gato» first while the change builds: {ids:?}"
        );
        ready_with(&mut c, want).then_some(())
    });
    // Replaced: the pin of the model before goes, and the model can be dropped.
    until("the model before let go", || common::ok(&drop_model(&mut c, MODEL)).then_some(()));
    let r = drop_model(&mut c, OTHER);
    assert_eq!(code(&r), Some(EMBEDDING_MODEL_IN_USE.code), "the index still uses it: {r:?}");
    assert!(n.stop().success());
}

/// How long the model before is checked to stay pinned while the third node is down.
#[cfg(target_os = "linux")]
const KEPT: Duration = Duration::from_secs(3);

#[cfg(target_os = "linux")]
fn the_model_before_stays_pinned_until_every_node_built_the_new_definition() {
    let (d1, d2, d3) = (
        common::DataDir::new("embed-redefine-r1"),
        common::DataDir::new("embed-redefine-r2"),
        common::DataDir::new("embed-redefine-r3"),
    );
    let n1 = start_self("one", &[], Some(&d1.0), &[]);
    assert!(n1.wait_ready(common::READY));
    let seed = [n1.peer_addr().to_string()];
    let n2 = start_self("one", &seed, Some(&d2.0), &[]);
    assert!(n2.wait_ready(common::READY));
    let mut n3 = start_self("one", &seed, Some(&d3.0), &[]);
    assert!(n3.wait_ready(common::READY));
    let mut c1 = Client::new(&n1);
    let mut c2 = Client::new(&n2);
    load(&mut c1, &static_file());
    let swapped = [ROWS[0], ROWS[3], ROWS[2], ROWS[1], ROWS[4]];
    load_of(&mut c1, OTHER, &static_file_of(OTHER, &swapped));
    insert(&mut c1, embed::texts());
    let spec = Document::new()
        .with("name", "ix")
        .with("type", "vectorSearch")
        .with("definition", defined(MODEL, 4, "float"));
    let r = c1.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let first = defined(MODEL, 4, "float");
    let Some(Value::Array(fields)) = first.get("fields") else { panic!() };
    let Some(Value::Document(first)) = fields.first() else { panic!() };
    // Every node holds the collection and serves the index.
    {
        let mut c3 = Client::new(&n3);
        until("the index READY on the three nodes", || {
            [&mut c1, &mut c2, &mut c3].into_iter().all(|c| ready_with(c, first)).then_some(())
        });
    }

    // The third node goes down: the first two build the new definition, and the model before stays pinned because
    // the third has not built it yet.
    n3.terminate();
    let to_other = defined(OTHER, 4, "float");
    let r = c1.run(
        "db",
        Document::new()
            .with("updateSearchIndex", "c")
            .with("name", "ix")
            .with("definition", to_other.clone()),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let Some(Value::Array(fields)) = to_other.get("fields") else { panic!() };
    let Some(Value::Document(want)) = fields.first() else { panic!() };
    until("the new definition READY on the two live nodes", || {
        (ready_with(&mut c1, want) && ready_with(&mut c2, want)).then_some(())
    });
    let end = std::time::Instant::now() + KEPT;
    while std::time::Instant::now() < end {
        let r = drop_model(&mut c1, MODEL);
        assert_eq!(
            code(&r),
            Some(EMBEDDING_MODEL_IN_USE.code),
            "the model before let go while a node that serves the index has not built the new definition: {r:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    // Back, the third node builds the new definition and the pin of the model before goes.
    n3.restart().unwrap();
    assert!(n3.wait_ready(common::READY));
    let mut c3 = Client::new(&n3);
    until("the new definition READY on the third node", || ready_with(&mut c3, want).then_some(()));
    until("the model before let go", || common::ok(&drop_model(&mut c1, MODEL)).then_some(()));
    let r = drop_model(&mut c1, OTHER);
    assert_eq!(code(&r), Some(EMBEDDING_MODEL_IN_USE.code), "the index still uses it: {r:?}");
    assert!(n3.stop().success());
    assert!(n2.stop().success());
    assert!(n1.stop().success());
}
