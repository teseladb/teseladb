//! `storedSource` in a vector index and `returnStoredSource` in `$vectorSearch` (026 FR-076).

use teseladb_bson::{Document, Value};

use super::super::*;
use super::{corpus, floats};
use crate::definition::StoredSource;

fn definition(stored: Option<Value>) -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let mut def = Document::new().with("fields", Value::Array(vec![Value::Document(vector)]));
    if let Some(s) = stored {
        def.push("storedSource", s);
    }
    VectorDefinition::parse(&def).expect("valid")
}

fn include(paths: &[&str]) -> Value {
    let list = Value::Array(paths.iter().map(|p| Value::from(*p)).collect());
    Value::Document(Document::new().with("include", list))
}

fn query(return_stored: Option<Value>) -> Result<VectorQuery, String> {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[1.0, 0.2, 0.1]))
        .with("numCandidates", 10)
        .with("limit", 3);
    if let Some(r) = return_stored {
        d.push("returnStoredSource", r);
    }
    VectorQuery::parse(&d).map_err(|e| e.0)
}

fn docs(ix: &VectorIndexer, q: &VectorQuery) -> Result<Vec<Document>, String> {
    ix.search(q).map(|f| f.into_iter().map(|f| f.doc).collect()).map_err(|e| e.0)
}

#[test]
fn a_vector_definition_keeps_its_stored_source() {
    assert_eq!(definition(None).stored_source, StoredSource::None);
    assert_eq!(definition(Some(Value::Boolean(true))).stored_source, StoredSource::All);
    let kept = definition(Some(include(&["g"])));
    assert_eq!(kept.stored_source, StoredSource::Include(vec!["g".to_owned()]));
    let shown = kept.normalized();
    assert_eq!(shown.get("storedSource"), Some(&include(&["g"])));
    assert!(definition(None).normalized().get("storedSource").is_none());
    let bad = Document::new().with("fields", Value::Array(Vec::new())).with("storedSource", 1);
    let err = VectorDefinition::parse(&bad).expect_err("refused").message("");
    assert_eq!(err, "\"storedSource\" must be a boolean or document");
}

#[test]
fn return_stored_source_gives_the_fields_the_index_keeps() {
    let mut ix = VectorIndexer::new(definition(Some(include(&["g"]))));
    ix.apply(corpus());
    let q = query(Some(Value::Boolean(true))).expect("valid");
    assert!(q.return_stored_source);
    let found = docs(&ix, &q).expect("runs");
    assert_eq!(found.len(), 3);
    for d in &found {
        let names: Vec<&str> = d.iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["_id", "g"], "{d:?}");
    }
    // Without it the whole documents come back.
    let whole = docs(&ix, &query(Some(Value::Boolean(false))).expect("valid")).expect("runs");
    assert!(whole.iter().all(|d| d.get("v").is_some() && d.get("n").is_some()));
    assert!(!query(None).expect("valid").return_stored_source);
}

#[test]
fn return_stored_source_needs_an_index_that_keeps_some() {
    let mut ix = VectorIndexer::new(definition(None));
    ix.apply(corpus());
    let err = docs(&ix, &query(Some(Value::Boolean(true))).expect("valid")).expect_err("refused");
    // Only the first sentence of `$search`'s message, as the reference search server 1.70.6 gives
    // it for `$vectorSearch` (026 T203).
    assert_eq!(err, "storedSource is not configured for this index.");
    let shape = query(Some(Value::from("yes"))).expect_err("refused");
    assert_eq!(shape, "\"returnStoredSource\" must be a boolean");
}
