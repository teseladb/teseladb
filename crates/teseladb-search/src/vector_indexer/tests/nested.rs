//! Nested embeddings (026 FR-073): `nestedRoot` in the definition, `parentFilter` and
//! `nestedOptions.scoreMode` in the query.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::floats;
use crate::definition::NESTED_ROOT;
use crate::query::vector_search::PARENT_FILTER;

const PREFIX: &str = "userCommand.indexes[0].";

fn field(t: &str, path: &str) -> Document {
    Document::new().with("type", t).with("path", path)
}

fn vector(path: &str) -> Document {
    field("vector", path).with("numDimensions", 2).with("similarity", "euclidean")
}

fn nested_def(root: Option<&str>, fields: Vec<Document>) -> Document {
    let mut d = Document::new()
        .with("fields", Value::Array(fields.into_iter().map(Value::Document).collect()));
    if let Some(r) = root {
        d.push(NESTED_ROOT, r);
    }
    d
}

fn definition() -> VectorDefinition {
    let fields =
        vec![vector("sections.v"), field("filter", "sections.page"), field("filter", "kind")];
    VectorDefinition::parse(&nested_def(Some("sections"), fields)).expect("valid")
}

fn section(v: [f64; 2], page: i32) -> Value {
    Value::Document(Document::new().with("v", floats(&v)).with("page", page))
}

/// Document 1 has a section right at the query and one far; document 2 two sections a little
/// off; document 3 one section far, of another kind.
fn docs() -> Vec<(Vec<u8>, Option<Document>)> {
    let d = |id: i32, kind: &str, sections: Vec<Value>| {
        let doc = Document::new()
            .with("_id", id)
            .with("kind", kind)
            .with("sections", Value::Array(sections));
        (vec![id as u8], Some(doc))
    };
    vec![
        d(1, "a", vec![section([0.0, 0.0], 1), section([9.0, 9.0], 2)]),
        d(2, "a", vec![section([0.5, 0.0], 1), section([0.0, 0.5], 3)]),
        d(3, "b", vec![section([3.0, 0.0], 5)]),
    ]
}

fn indexer() -> VectorIndexer {
    let mut ix = VectorIndexer::new(definition());
    ix.apply(docs());
    ix
}

fn query_at(
    path: &str,
    exact: bool,
    edit: impl FnOnce(&mut Document),
) -> Result<VectorQuery, String> {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", path)
        .with("queryVector", floats(&[0.0, 0.0]))
        .with("limit", 10);
    match exact {
        true => d.push("exact", true),
        false => d.push("numCandidates", 10),
    }
    edit(&mut d);
    VectorQuery::parse(&d).map_err(|e| e.0)
}

fn query(edit: impl FnOnce(&mut Document)) -> Result<VectorQuery, String> {
    query_at("sections.v", false, edit)
}

fn run(ix: &VectorIndexer, q: &VectorQuery) -> Result<Vec<(i32, f32)>, String> {
    let found = ix.search(q).map_err(|e| e.0)?;
    Ok(found
        .into_iter()
        .map(|f| match f.doc.get("_id") {
            Some(Value::Int32(id)) => (*id, f.score),
            other => panic!("{other:?}"),
        })
        .collect())
}

fn ids(found: &[(i32, f32)]) -> Vec<i32> {
    found.iter().map(|(id, _)| *id).collect()
}

#[test]
fn the_definition_keeps_nested_root_and_refuses_chunking_with_it() {
    let def = definition();
    assert_eq!(def.nested_root.as_deref(), Some("sections"));
    let shown = def.normalized();
    assert_eq!(shown.get(NESTED_ROOT), Some(&Value::from("sections")));
    assert!(
        VectorDefinition::parse(&nested_def(None, vec![vector("v")]))
            .expect("valid")
            .nested_root
            .is_none()
    );
    let bad = nested_def(None, vec![vector("v")]).with(NESTED_ROOT, 3);
    let err = VectorDefinition::parse(&bad).expect_err("refused").message(PREFIX);
    assert_eq!(err, format!("\"{PREFIX}{NESTED_ROOT}\" must be a string"));
    let chunked = Document::new()
        .with("type", "autoEmbed")
        .with("path", "sections.text")
        .with("model", "m")
        .with("modality", "text")
        .with("chunking", Document::new().with("strategy", "fixed"));
    let with_chunking = nested_def(Some("sections"), vec![chunked]);
    let err = VectorDefinition::read(&with_chunking).expect_err("refused").message(PREFIX);
    assert_eq!(
        err,
        format!("\"{PREFIX}fields[0].chunking\" cannot be set in an index with \"{NESTED_ROOT}\"")
    );
}

#[test]
fn each_element_is_a_vector_and_each_document_comes_once_scored_by_the_mode() {
    let ix = indexer();
    let max = run(&ix, &query(|_| {}).expect("valid")).expect("runs");
    assert_eq!(ids(&max), [1, 2, 3]);
    assert_eq!(max[0].1, 1.0, "document 1 scores its best section");
    let avg = query(|d| {
        d.push("nestedOptions", Document::new().with("scoreMode", "avg"));
    })
    .expect("valid");
    let avg = run(&ix, &avg).expect("runs");
    // Document 1's far section pulls its mean (about 0.5) below document 2's (0.8).
    assert_eq!(ids(&avg), [2, 1, 3]);
    assert!((avg[1].1 - (1.0 + 1.0 / 163.0) / 2.0).abs() < 1e-6, "{avg:?}");
    // The same with an exact search.
    let exact = query_at("sections.v", true, |_| {}).expect("valid");
    assert_eq!(ids(&run(&ix, &exact).expect("runs")), [1, 2, 3]);
}

#[test]
fn filter_reads_the_elements_and_parent_filter_the_document() {
    let ix = indexer();
    // Only sections of page 3 or more: document 1 has none, document 2 its second.
    let nested = query(|d| {
        d.push("filter", Document::new().with("sections.page", Document::new().with("$gte", 3)));
    })
    .expect("valid");
    let found = run(&ix, &nested).expect("runs");
    assert_eq!(ids(&found), [2, 3]);
    assert!((found[0].1 - 1.0 / 1.25).abs() < 1e-6, "{found:?}");
    let parent =
        query(|d| d.push(PARENT_FILTER, Document::new().with("kind", "b"))).expect("valid");
    assert_eq!(ids(&run(&ix, &parent).expect("runs")), [3]);
    let both = query(|d| {
        d.push(PARENT_FILTER, Document::new().with("kind", "a"));
        d.push("filter", Document::new().with("sections.page", 1));
    })
    .expect("valid");
    assert_eq!(ids(&run(&ix, &both).expect("runs")), [1, 2]);
}

/// Without `nestedRoot`, `parentFilter` filters the documents with `filter`, as the reference
/// search server 1.70.6 does (026 T203).
#[test]
fn parent_filter_without_nested_root_filters_the_documents() {
    let mut flat = VectorIndexer::new(
        VectorDefinition::parse(&nested_def(None, vec![vector("v"), field("filter", "kind")]))
            .expect("valid"),
    );
    let d = |id: i32, kind: &str, v: [f64; 2]| {
        let doc = Document::new().with("_id", id).with("kind", kind).with("v", floats(&v));
        (vec![id as u8], Some(doc))
    };
    flat.apply(vec![d(1, "a", [0.0, 0.0]), d(2, "b", [0.1, 0.0]), d(3, "a", [1.0, 0.0])]);
    let q = query_at("v", false, |d| d.push(PARENT_FILTER, Document::new().with("kind", "a")))
        .expect("valid");
    assert_eq!(ids(&run(&flat, &q).expect("runs")), [1, 3]);
    let both = query_at("v", true, |d| {
        d.push(PARENT_FILTER, Document::new().with("kind", "a"));
        d.push("filter", Document::new().with("kind", "b"));
    })
    .expect("valid");
    assert!(run(&flat, &both).expect("runs").is_empty());
}

#[test]
fn parent_filter_paths_are_indexed_filters() {
    let ix = indexer();
    let unindexed =
        query(|d| d.push(PARENT_FILTER, Document::new().with("other", 1))).expect("valid");
    assert_eq!(
        run(&ix, &unindexed).expect_err("refused"),
        "Path 'other' needs to be indexed as filter"
    );
    let shape = query(|d| d.push(PARENT_FILTER, 1)).expect_err("refused");
    assert!(shape.starts_with(&format!("\"{PARENT_FILTER}\"")), "{shape}");
}
