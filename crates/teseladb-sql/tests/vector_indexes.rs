//! The vector indexes a table describes to the planner (026 FR-053): from a vector index's definition, each `vector`
//! field with its similarity, the `filter` fields a prefilter may name, and whether its search is exact; the table's
//! source gives them to the rule that searches them.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::index_vector_searches;
use teseladb_sql::source::{CollectionSource, TableKind};
use teseladb_sqlplan::expr::TableSource;
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};

fn field(pairs: &[(&str, Value)]) -> Value {
    let mut doc = Document::new();
    for (key, value) in pairs {
        doc.push(*key, value.clone());
    }
    Value::Document(doc)
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

fn definition() -> Document {
    let fields = vec![
        field(&[
            ("type", text("vector")),
            ("path", text("embedding")),
            ("numDimensions", Value::Int32(3)),
            ("similarity", text("cosine")),
        ]),
        field(&[
            ("type", text("vector")),
            ("path", text("image")),
            ("numDimensions", Value::Int32(2)),
            ("similarity", text("dotProduct")),
            ("indexingMethod", text("flat")),
        ]),
        field(&[("type", text("filter")), ("path", text("category"))]),
        field(&[("type", text("filter")), ("path", text("year"))]),
        // An automatic embedding keeps its vectors out of the documents: no column orders by it.
        field(&[
            ("type", text("autoEmbed")),
            ("path", text("body")),
            ("numDimensions", Value::Int32(256)),
            ("similarity", text("cosine")),
        ]),
    ];
    let mut definition = Document::new();
    definition.push("fields", Value::Array(fields));
    definition
}

#[test]
fn each_vector_field_of_a_definition_is_an_index_the_planner_may_search() {
    let filters = vec!["category".to_owned(), "year".to_owned()];
    assert_eq!(
        index_vector_searches("by_meaning", &definition()),
        vec![
            VectorIndex {
                name: "by_meaning".into(),
                path: "embedding".into(),
                similarity: VectorSimilarity::Cosine,
                filters: filters.clone(),
                exact: false,
            },
            VectorIndex {
                name: "by_meaning".into(),
                path: "image".into(),
                similarity: VectorSimilarity::DotProduct,
                filters,
                exact: true,
            },
        ]
    );
}

#[test]
fn a_definition_without_vector_fields_or_with_an_unknown_similarity_gives_none() {
    assert!(index_vector_searches("empty", &Document::new()).is_empty());
    let mut odd = Document::new();
    odd.push(
        "fields",
        Value::Array(vec![field(&[
            ("type", text("vector")),
            ("path", text("embedding")),
            ("numDimensions", Value::Int32(3)),
            ("similarity", text("manhattan")),
        ])]),
    );
    assert!(index_vector_searches("odd", &odd).is_empty());
}

#[test]
fn a_collection_s_source_gives_its_indexes_to_the_planner() {
    let schema = Rc::new(Schema::new(vec![Field::new("_id", DataType::Int64, true)]));
    let name = TableName::new("shop", "docs");
    let plain = CollectionSource::new(name.clone(), Rc::clone(&schema), TableKind::Collection);
    assert!(plain.vector_indexes().is_empty());
    let indexes = index_vector_searches("by_meaning", &definition());
    let source = CollectionSource::new(name, schema, TableKind::Collection)
        .with_vector_indexes(indexes.clone());
    assert_eq!(source.vector_indexes(), indexes.as_slice());
}
