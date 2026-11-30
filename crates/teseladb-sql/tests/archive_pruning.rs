//! The files of the cold tier a statement's filter rules out by the manifest (025 FR-067, T154, first part): a file is
//! skipped only when no value between its least and greatest can meet the filter the scan evaluates on the bytes.
//! Row groups by their statistics, pages by their index and values by the Bloom filter come with the reader of the
//! file format (T137, T139).

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sql::archive::{Bounds, prune};
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::{CollectionSource, TableKind, scan_request};
use teseladb_sqlplan::expr::{col, lit};

fn bounds(min: Document, max: Document) -> Bounds {
    Bounds::from_entry(&min.to_bytes().unwrap(), &max.to_bytes().unwrap())
}

/// A file whose `total` goes from 10 to 20, `createdAt` within January, `country` from "DE" to "FR".
fn january() -> Bounds {
    bounds(
        Document::new()
            .with("total", 10_i64)
            .with("createdAt", Value::DateTime(1_000))
            .with("country", "DE"),
        Document::new()
            .with("total", 20_i64)
            .with("createdAt", Value::DateTime(2_000))
            .with("country", "FR"),
    )
}

fn condition(field: &str, op: &str, value: impl Into<Value>) -> Document {
    Document::new().with(field, Document::new().with(op, value.into()))
}

#[test]
fn a_file_is_ruled_out_when_no_value_between_its_bounds_meets_a_condition() {
    let file = january();
    assert!(!prune(&condition("total", "$gt", 20_i64), &file));
    assert!(prune(&condition("total", "$gte", 20_i64), &file));
    assert!(!prune(&condition("total", "$lt", 10_i64), &file));
    assert!(prune(&condition("total", "$lte", 10_i64), &file));
    assert!(!prune(&condition("total", "$eq", 25_i32), &file), "numbers compare across types");
    assert!(prune(&condition("total", "$eq", 15.5), &file));
    assert!(!prune(&condition("createdAt", "$gte", Value::DateTime(5_000)), &file));
    assert!(!prune(&condition("country", "$eq", "IT"), &file));
    assert!(prune(&condition("country", "$ne", "IT"), &file));
}

#[test]
fn a_file_is_kept_when_its_bounds_say_nothing_of_the_condition() {
    let file = january();
    assert!(prune(&condition("price", "$gt", 1_000_i64), &file), "no bounds for the field");
    assert!(prune(&condition("total", "$gt", "many"), &file), "types that do not compare");
    assert!(prune(&condition("total", "$in", Value::Array(vec![])), &file), "another operator");
    assert!(prune(&Document::new(), &file));
    let constant =
        bounds(Document::new().with("country", "ES"), Document::new().with("country", "ES"));
    assert!(!prune(&condition("country", "$ne", "ES"), &constant), "only ES in the file");
}

#[test]
fn the_filter_of_the_scan_rules_out_files_through_its_and_and_its_or() {
    let schema = SqlSchema::new(
        vec![
            Field::new("total", DataType::Int64, true),
            Field::new("country", DataType::Utf8, true),
        ],
        Source::Declared,
    );
    let orders = CollectionSource::new(
        TableName::new("shop", "orders"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    );
    let filters = [col("total").gt(lit(50_i64)), col("country").eq(lit("ES"))];
    let request = scan_request(&orders, None, &filters, None);
    let prefilter = request.prefilter.expect("a filter on the bytes");
    assert!(!prune(&prefilter, &january()), "total never above 20");
    let busy = bounds(
        Document::new().with("total", 40_i64).with("country", "AT"),
        Document::new().with("total", 90_i64).with("country", "BE"),
    );
    // Text: the bytes' filter keeps values that are not strings, so the bounds of a text alone never rule it out.
    assert!(prune(&prefilter, &busy));
}
