//! What a statement's filter rules out of the cold tier (025 FR-067, T154): files by the manifest's least and
//! greatest values, row groups by their statistics, pages by their index, row groups by the Bloom filter of `_id` or
//! of the rule's field, and the column chunks the statement does not ask for. Nothing it rules out could meet the
//! filter, so the rows read are the same as without pruning.

mod archive_support;

use std::collections::HashMap;
use std::rc::Rc;

use archive_support as support;
use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::file::metadata::ParquetMetaDataReader;
use teseladb_sql::archive::ArchiveScan;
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

/// Scans the file of documents `0..rows` (row groups of 100 rows, pages of 10) with `filter`, all columns or
/// `projection`; also the same scan without the filter, which the pruned one must agree with on what meets it.
fn scan_with(
    rows: i64,
    filter: Option<Document>,
    projection: Option<&[usize]>,
) -> (support::Run, usize) {
    let schema = support::table(true);
    let file = support::written(&schema, 0..rows, 100, 10);
    let store = HashMap::from([("f".to_owned(), file.bytes.clone())]);
    let read = support::read_of("f", file.bytes.len(), (b"k", b"l"));
    let scan = ArchiveScan::new(vec![read], Rc::clone(&schema), projection, filter);
    (support::run(scan, &store), file.bytes.len())
}

/// The `_id` of the documents `0..rows` that meet `keep`.
fn expected(rows: i64, keep: impl Fn(i64) -> bool) -> Vec<i64> {
    (0..rows).filter(|&i| keep(i)).collect()
}

#[test]
fn row_groups_whose_statistics_rule_out_the_filter_are_not_read() {
    // Rows are in the order of `createdAt`: day i / 10, so a row group of 100 rows holds ten days.
    let late = condition("createdAt", "$gte", Value::DateTime(45 * support::DAY));
    let (run, _) = scan_with(600, Some(late), None);
    assert_eq!(run.error, None);
    assert_eq!(run.stats.row_groups_pruned, 4, "{:?}", run.stats);
    assert_eq!(run.stats.row_groups_read, 2);
    let ids = support::ids(&run.batches);
    let wanted = expected(600, |i| i / 10 >= 45);
    assert!(wanted.iter().all(|i| ids.contains(i)), "every row the filter keeps is read");
    assert!(ids.iter().all(|i| *i >= 400), "nothing of the pruned groups");
}

#[test]
fn pages_whose_index_rules_out_the_filter_are_skipped() {
    let one_day = Document::new().with(
        "$and",
        vec![
            Value::from(condition("createdAt", "$gte", Value::DateTime(12 * support::DAY))),
            Value::from(condition("createdAt", "$lt", Value::DateTime(13 * support::DAY))),
        ],
    );
    let (run, _) = scan_with(300, Some(one_day), None);
    assert_eq!(run.error, None);
    assert_eq!(run.stats.row_groups_read, 1, "{:?}", run.stats);
    assert!(run.stats.pages_pruned >= 9, "nine of the group's ten pages: {:?}", run.stats);
    assert_eq!(support::ids(&run.batches), expected(300, |i| i / 10 == 12));
}

#[test]
fn a_lookup_by_id_skips_the_row_groups_whose_bloom_filter_lacks_it() {
    // Even identifiers only: 251 lies between the bounds of the second row group, which does not hold it.
    let schema = support::table(true);
    let file = support::written(&schema, (0..800).step_by(2), 100, 10);
    let store = HashMap::from([("f".to_owned(), file.bytes.clone())]);
    let lookup = |id: i64| {
        let read = support::read_of("f", file.bytes.len(), (b"k", b"l"));
        let filter = condition("_id", "$eq", id);
        support::run(ArchiveScan::new(vec![read], Rc::clone(&schema), None, Some(filter)), &store)
    };
    let absent = lookup(251);
    assert_eq!(absent.error, None);
    assert_eq!(absent.stats.row_groups_pruned, 3, "{:?}", absent.stats);
    assert_eq!(absent.stats.row_groups_bloom, 1, "{:?}", absent.stats);
    assert_eq!(absent.stats.row_groups_read, 0);
    assert!(absent.batches.is_empty());

    let present = lookup(250);
    assert_eq!(present.stats.row_groups_bloom, 0, "{:?}", present.stats);
    assert_eq!(present.stats.row_groups_read, 1);
    assert!(support::ids(&present.batches).contains(&250));
}

#[test]
fn only_the_chunks_of_the_asked_columns_are_read() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..400, 100, 10);
    let store = HashMap::from([("f".to_owned(), file.bytes.clone())]);
    let read = support::read_of("f", file.bytes.len(), (b"k", b"l"));
    let run =
        support::run(ArchiveScan::new(vec![read], Rc::clone(&schema), Some(&[0]), None), &store);
    assert_eq!(run.error, None);
    assert_eq!(support::ids(&run.batches), (0..400).collect::<Vec<_>>());
    // The chunks of the columns not asked for: no request touches them.
    let metadata =
        ParquetMetaDataReader::new().parse_and_finish(&Bytes::from(file.bytes.clone())).unwrap();
    for group in metadata.row_groups() {
        for chunk in group.columns() {
            let name = chunk.column_path().string();
            if name == "_id" || name == "_key" {
                continue;
            }
            let (start, len) = chunk.byte_range();
            for (_, offset, length) in &run.requests {
                let (offset, end) = (*offset, offset + u64::from(*length));
                assert!(end <= start || offset >= start + len, "{name} was read: {offset}..{end}");
            }
        }
    }
}

#[test]
fn a_filter_through_or_prunes_row_groups_but_keeps_every_row_that_meets_it() {
    let either = Document::new().with(
        "$or",
        vec![
            Value::from(condition("createdAt", "$lt", Value::DateTime(5 * support::DAY))),
            Value::from(condition("createdAt", "$gte", Value::DateTime(55 * support::DAY))),
        ],
    );
    let (run, _) = scan_with(600, Some(either), None);
    assert_eq!(run.error, None);
    assert_eq!(run.stats.row_groups_pruned, 4, "{:?}", run.stats);
    let ids = support::ids(&run.batches);
    assert!(expected(600, |i| i / 10 < 5 || i / 10 >= 55).iter().all(|i| ids.contains(i)));
}

/// Documents 0 to 19 of `support::document`, with `mixed` a number but in document 3 (a text), and `sparse` null in
/// the even documents and `i` in the odd ones.
fn varied_rows() -> Vec<teseladb_sql::archive::file::ArchiveRow> {
    (0..20_i64)
        .map(|i| {
            let bytes = support::document(i);
            let mut doc = Document::from(teseladb_bson::RawDoc::from_bytes(&bytes).unwrap());
            doc.push("mixed", if i == 3 { Value::from("x") } else { Value::from(i) });
            doc.push("sparse", if i % 2 == 0 { Value::Null } else { Value::from(i) });
            teseladb_sql::archive::file::ArchiveRow {
                key: support::key(i),
                doc: doc.to_bytes().unwrap(),
            }
        })
        .collect()
}

fn entry_bounds(schema: &teseladb_columns::datatypes::SchemaRef) -> Bounds {
    let layout = teseladb_sql::archive::file::FileLayout::default();
    let written =
        teseladb_sql::archive::file::write_file(schema, &support::header(), varied_rows(), layout)
            .unwrap();
    Bounds::from_entry(&written.min, &written.max)
}

#[test]
fn a_file_of_a_collection_without_a_schema_is_ruled_out_by_the_bounds_of_its_documents_fields() {
    // The archive job writes with the schema the catalogue holds: none before a SQL statement sampled one.
    let schema = Rc::new(SqlSchema::new(Vec::new(), Source::Sampled).table_schema());
    let file = entry_bounds(&schema);
    assert!(!prune(&condition("total", "$gte", 5_000_i64), &file), "{file:?}");
    assert!(prune(&condition("total", "$gte", 50_i64), &file));
    assert!(!prune(&condition("country", "$eq", "IT"), &file));
    assert!(prune(&condition("country", "$eq", "FR"), &file));
    assert!(!prune(&condition("sparse", "$gt", 19_i64), &file), "nulls are left out");
    assert!(prune(&condition("sparse", "$eq", 19_i64), &file));
    assert!(prune(&condition("mixed", "$gt", 1_000_i64), &file), "two kinds of value: no bounds");
}

#[test]
fn a_field_the_table_has_no_column_for_is_bounded_by_the_documents() {
    let file = entry_bounds(&support::table(false));
    assert!(!prune(&condition("total", "$gt", 99_i64), &file), "the column's bounds");
    assert!(!prune(&condition("country", "$lt", "ES"), &file), "{file:?}");
    assert!(prune(&condition("country", "$lte", "ES"), &file));
}
