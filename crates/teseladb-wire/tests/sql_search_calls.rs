//! The node's searcher of a statement's search functions (026 FR-054, FR-055): `vector_search()` gives the rows of
//! `$vectorSearch`, `text_search()` those of `$search`, `hybrid_search()` fuses both; a user who may not read the
//! table is refused.

mod common;

use std::sync::Arc;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_sql::table_search::{
    Fusion, ID_COLUMN, SCORE_COLUMN, SearchCall, SearchFunction, SearchQuery, TableSearcher,
};
use teseladb_wire::commands::sql::search::{Authorized, SqlSearch};

const DB: &str = "t";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

/// Collection `c` with a text index `default` and a vector index `vi` over `v`, filtered by `n`.
fn searcher() -> SqlSearch<Mem> {
    let mut m = Mem::new();
    let docs = (1..=3)
        .map(|i| {
            doc(&[
                ("_id", i.into()),
                ("v", Value::Array(vec![Value::Double(f64::from(i)), Value::Double(0.0)])),
                ("n", i.into()),
                ("t", if i == 2 { "gato negro" } else { "perro" }.into()),
            ])
        })
        .collect();
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
    let vector = Document::new().with(
        "fields",
        arr(vec![
            Document::new()
                .with("type", "vector")
                .with("path", "v")
                .with("numDimensions", 2)
                .with("similarity", "euclidean"),
            Document::new().with("type", "filter").with("path", "n"),
        ]),
    );
    let text = Document::new().with("mappings", Document::new().with("dynamic", true));
    let indexes = arr(vec![
        Document::new().with("name", "vi").with("type", "vectorSearch").with("definition", vector),
        Document::new().with("name", "default").with("definition", text),
    ]);
    let made = m.run(DB, Document::new().with("createSearchIndexes", "c").with("indexes", indexes));
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let shared = Arc::new(std::mem::take(&mut m.shared));
    SqlSearch::new(m, shared)
}

fn call(function: SearchFunction, index: &str, query: SearchQuery) -> SearchCall {
    SearchCall {
        function,
        table: "c".to_owned(),
        index: index.to_owned(),
        text_index: None,
        query,
        k: 2,
        filter: None,
        num_candidates: None,
        exact: true,
        fusion: Fusion::Rank,
    }
}

/// The `_id` of each row, and whether each has a score.
fn ids(rows: &[Document]) -> Vec<Value> {
    for r in rows {
        assert!(matches!(r.get(SCORE_COLUMN), Some(Value::Double(_))), "{r:?}");
    }
    rows.iter().map(|r| field(r, ID_COLUMN).clone()).collect()
}

#[test]
fn each_search_function_gives_the_rows_of_its_stage() {
    let mut s = searcher();
    assert_eq!(format!("{s:?}"), "SqlSearch { .. }");
    let near = SearchQuery::Vector(vec![3.0, 0.0]);
    let rows = s.search(DB, &call(SearchFunction::Vector, "vi", near.clone())).unwrap();
    assert_eq!(ids(&rows), [Value::Int32(3), Value::Int32(2)]);
    // Approximate, with a filter on `n`.
    let filtered = SearchCall {
        exact: false,
        filter: Some(Document::new().with("n", Document::new().with("$lt", 3))),
        ..call(SearchFunction::Vector, "vi", near.clone())
    };
    assert_eq!(ids(&s.search(DB, &filtered).unwrap()), [Value::Int32(2), Value::Int32(1)]);
    let gato = SearchQuery::Text("gato".to_owned());
    let rows = s.search(DB, &call(SearchFunction::Text, "default", gato.clone())).unwrap();
    assert_eq!(ids(&rows), [Value::Int32(2)]);
    // A text search of a vector is no text search: no rows.
    assert!(s.search(DB, &call(SearchFunction::Text, "default", near.clone())).unwrap().is_empty());
    // Fused with the text search, which a vector does not run: the vector search's order, with fused scores.
    let hybrid = SearchCall {
        text_index: Some("default".to_owned()),
        query: near,
        ..call(SearchFunction::Hybrid, "vi", gato)
    };
    let rows = s.search(DB, &hybrid).unwrap();
    assert_eq!(ids(&rows), [Value::Int32(3), Value::Int32(2)]);
    assert_eq!(rows[0].get(SCORE_COLUMN), Some(&Value::Double(1.0 / 61.0)));
    s.read_at((1, 0));
}

#[test]
fn a_user_who_may_not_read_the_table_is_refused() {
    let mut refused = Authorized { inner: Box::new(searcher()), privileges: Some(Vec::new()) };
    let near = SearchQuery::Vector(vec![1.0, 0.0]);
    let e = refused.search(DB, &call(SearchFunction::Vector, "vi", near.clone())).unwrap_err();
    assert!(e.to_string().contains("not authorized on t to execute command { sql: ... }"), "{e}");
    let mut open = Authorized { inner: Box::new(searcher()), privileges: None };
    let rows = open.search(DB, &call(SearchFunction::Vector, "vi", near)).unwrap();
    assert_eq!(ids(&rows), [Value::Int32(1), Value::Int32(2)]);
    open.read_at((1, 0));
}
