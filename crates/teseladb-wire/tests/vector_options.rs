//! Options of a vector index and of `$vectorSearch` through the commands (026 T195 to T199):
//! `storedSource` and `returnStoredSource` (FR-076).

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};

const DB: &str = "t";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

/// A node with collection `c` of `docs` and vector index `vi` of `definition`.
fn node(docs: Vec<Document>, definition: Document) -> Mem {
    let mut m = Mem::new();
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
    let index = Document::new()
        .with("name", "vi")
        .with("type", "vectorSearch")
        .with("definition", definition);
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    m
}

fn vector_field() -> Document {
    Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean")
}

fn plain_docs() -> Vec<Document> {
    (1..=4)
        .map(|i| {
            doc(&[
                ("_id", i.into()),
                ("v", floats(&[f64::from(i), 0.0])),
                ("g", format!("g{i}").as_str().into()),
                ("n", i.into()),
            ])
        })
        .collect()
}

/// The reply of `aggregate` on `c` with `stage` first.
fn aggregate(m: &mut Mem, stage: Document) -> Document {
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![Document::new().with("$vectorSearch", stage)]))
        .with("cursor", Document::new());
    m.run(DB, cmd)
}

fn batch(r: &Document) -> Vec<Document> {
    match field(r, "cursor.firstBatch") {
        Value::Array(items) => items
            .iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

fn search(edit: impl FnOnce(Document) -> Document) -> Document {
    edit(
        Document::new()
            .with("index", "vi")
            .with("path", "v")
            .with("queryVector", floats(&[0.0, 0.0]))
            .with("numCandidates", 10)
            .with("limit", 2),
    )
}

#[test]
fn return_stored_source_gives_what_the_index_keeps() {
    let include = Document::new().with("include", Value::Array(vec!["g".into()]));
    let definition =
        Document::new().with("fields", arr(vec![vector_field()])).with("storedSource", include);
    let mut m = node(plain_docs(), definition);
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    let got = batch(&r);
    let want = vec![
        doc(&[("_id", 1.into()), ("g", "g1".into())]),
        doc(&[("_id", 2.into()), ("g", "g2".into())]),
    ];
    assert_eq!(got, want, "{r:?}");
    let whole = batch(&aggregate(&mut m, search(|d| d)));
    assert_eq!(whole[0].get("n"), Some(&Value::Int32(1)));
}

/// An index made on a view keeps the documents as the view gives them; on the collection the
/// stored source is still the index's, not the collection's document.
#[test]
fn return_stored_source_of_an_index_on_a_view_is_the_view_document() {
    let mut m = Mem::new();
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(plain_docs())));
    let set = Document::new().with("$set", Document::new().with("g", "seen"));
    let view =
        Document::new().with("create", "vw").with("viewOn", "c").with("pipeline", arr(vec![set]));
    assert_eq!(m.run(DB, view).get("ok"), Some(&Value::Double(1.0)));
    let include = Document::new().with("include", Value::Array(vec!["g".into()]));
    let definition =
        Document::new().with("fields", arr(vec![vector_field()])).with("storedSource", include);
    let index = Document::new()
        .with("name", "vi")
        .with("type", "vectorSearch")
        .with("definition", definition);
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "vw").with("indexes", arr(vec![index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    let want = vec![
        doc(&[("_id", 1.into()), ("g", "seen".into())]),
        doc(&[("_id", 2.into()), ("g", "seen".into())]),
    ];
    assert_eq!(batch(&r), want, "{r:?}");
}

#[test]
fn return_stored_source_on_an_index_without_it_is_refused() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    let Some(Value::String(msg)) = r.get("errmsg") else { panic!("{r:?}") };
    assert!(msg.contains("storedSource is not configured for this index"), "{msg}");
}
