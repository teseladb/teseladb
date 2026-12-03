//! The source of the rows of a table (025 FR-021, FR-030, T059): a block of columns becomes arrays without reading
//! its documents; a document is read against the schema; a value that does not fit its column is NULL and counts;
//! `_id` and `_doc` are always there; a view is read by its pipeline and a time series by its measurements; the
//! projection and the limit go down to the scan; the part of the filter that means the same for documents is
//! evaluated on the stored bytes and lets the zone maps rule out blocks; the filter is applied again with SQL's
//! comparison.

use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{
    Array, BinaryArray, BooleanArray, Decimal128Array, FixedSizeBinaryArray, Float64Array,
    Int64Array, ListArray, StringArray, StructArray, TimestampMillisecondArray,
};
use teseladb_columns::datatypes::{DataType, Field, Fields, TimeUnit};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces, path_key};
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::{BatchDecoder, CollectionSource, SourceError, TableKind, scan_request};
use teseladb_sqlplan::expr::{Expr, TableProviderFilterPushDown, TableSource, col, lit};

fn timestamp() -> DataType {
    DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
}

fn orders_schema() -> SqlSchema {
    SqlSchema::new(
        vec![
            Field::new("total", DataType::Int64, true),
            Field::new("price", DataType::Float64, true),
            Field::new("country", DataType::Utf8, true),
            Field::new("paid", DataType::Boolean, true),
            Field::new("at", timestamp(), true),
        ],
        Source::Declared,
    )
}

fn source(kind: TableKind) -> CollectionSource {
    CollectionSource::new(
        TableName::new("shop", "orders"),
        Rc::new(orders_schema().table_schema()),
        kind,
    )
}

fn doc(n: i64) -> Document {
    Document::new()
        .with("_id", Value::ObjectId([n as u8; 12]))
        .with("total", n)
        .with("price", n as f64 / 2.0)
        .with("country", if n % 2 == 0 { "ES" } else { "FR" })
        .with("paid", n % 3 == 0)
        .with("at", Value::DateTime(1_700_000_000_000 + n))
}

fn index_of(source: &CollectionSource, names: &[&str]) -> Vec<usize> {
    let schema = source.schema();
    names.iter().map(|n| schema.index_of(n).expect("a column")).collect()
}

fn int64(array: &dyn Array) -> Vec<Option<i64>> {
    array.as_any().downcast_ref::<Int64Array>().expect("int64").iter().collect()
}

#[test]
fn a_block_of_columns_becomes_arrays_without_reading_its_documents() {
    let mut builder = ColumnsBuilder::default();
    let docs: Vec<Vec<u8>> = (0..5).map(|n| doc(n).to_bytes().unwrap()).collect();
    for bytes in &docs {
        builder.add(RawDoc::from_bytes(bytes).unwrap());
    }
    let payload = builder.finish().expect("a column block");
    let view = ColumnsView::parse(&payload).unwrap();
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["_id", "total", "country", "at"]);
    let request = scan_request(&source, Some(&projection), &[], None);
    assert!(request.columns_serve, "{request:?}");
    let mut decoder = BatchDecoder::new(source.schema(), Some(&projection));
    decoder.push_columns(&view).unwrap();
    let batch = decoder.finish().unwrap();
    assert_eq!(batch.num_rows(), 5);
    assert_eq!(int64(batch.column(1).as_ref()), (0..5).map(Some).collect::<Vec<_>>());
    let ids = batch.column(0).as_any().downcast_ref::<FixedSizeBinaryArray>().unwrap();
    assert_eq!(ids.value(3), &[3u8; 12]);
    let countries = batch.column(2).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(countries.value(1), "FR");
    let at = batch.column(3).as_any().downcast_ref::<TimestampMillisecondArray>().unwrap();
    assert_eq!(at.value(4), 1_700_000_000_004);
    assert_eq!(batch.schema().field(3).data_type(), &timestamp());
    assert_eq!(decoder_mismatches(&source, &view), 0);
}

/// The numbers and dates of a block come out the same whether its columns are read at their stride (every value of
/// one fixed-width type, 025 campaign cycle 2) or cell by cell (several types in a column), and the same as the
/// documents give: with rows that hold no value, a 32-bit integer in a 64-bit column and an integer in a double one.
#[test]
fn a_blocks_numbers_and_dates_are_the_documents_whichever_way_their_column_is_read() {
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["total", "price", "at"]);
    let rows = |shape: fn(i64) -> Document| -> Vec<Vec<u8>> {
        (0..37).map(|n| shape(n).to_bytes().unwrap()).collect()
    };
    let shapes: [(&str, fn(i64) -> Document); 4] = [
        ("every value of its column's type", doc),
        ("rows without a value", |n| {
            let d = Document::new().with("_id", Value::ObjectId([n as u8; 12]));
            let d = if n % 3 == 0 { d } else { d.with("total", n) };
            let d = if n % 5 == 0 { d } else { d.with("price", n as f64 * 1.25) };
            if n % 7 == 0 { d } else { d.with("at", Value::DateTime(9_000 + n)) }
        }),
        ("a narrower integer and an integer for a double", |n| {
            doc(n).with("total", Value::Int32(n as i32)).with("price", Value::Int64(n * 3))
        }),
        ("several types in a column", |n| {
            let d = doc(n)
                .with("total", if n % 2 == 0 { Value::Int64(n) } else { Value::Int32(n as i32) });
            d.with("price", if n % 2 == 0 { Value::Double(n as f64) } else { Value::from("many") })
        }),
    ];
    for (what, shape) in shapes {
        let docs = rows(shape);
        let mut builder = ColumnsBuilder::default();
        for bytes in &docs {
            builder.add(RawDoc::from_bytes(bytes).unwrap());
        }
        let payload = builder.finish().expect("a column block");
        let view = ColumnsView::checked(&payload).unwrap();
        let mut by_columns = BatchDecoder::new(source.schema(), Some(&projection));
        by_columns.push_columns(&view).unwrap();
        let mut by_rows = BatchDecoder::new(source.schema(), Some(&projection));
        for bytes in &docs {
            by_rows.push_stored_row(bytes).unwrap();
        }
        assert_eq!(by_columns.mismatches(), by_rows.mismatches(), "{what}");
        assert_eq!(by_columns.finish().unwrap(), by_rows.finish().unwrap(), "{what}");
    }
}

/// The texts of a block come out the same whether their column is copied by its lengths (every value a text, 025
/// campaign cycle 3) or read cell by cell (a number among them, which a column of text takes as its digits), and the
/// same as the documents give: empty texts, texts of several bytes a letter and rows without a value.
#[test]
fn a_blocks_texts_are_the_documents_whichever_way_their_column_is_read() {
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["country", "total"]);
    let rows = |shape: fn(i64) -> Document| -> Vec<Vec<u8>> {
        (0..41).map(|n| shape(n).to_bytes().unwrap()).collect()
    };
    let shapes: [(&str, fn(i64) -> Document); 4] = [
        ("every value a text", doc),
        ("empty texts and letters of several bytes", |n| {
            doc(n).with("country", ["", "ñandú", "日本", "ES"][n as usize % 4])
        }),
        ("rows without a value", |n| {
            let d = Document::new().with("_id", Value::ObjectId([n as u8; 12])).with("total", n);
            if n % 3 == 0 { d } else { d.with("country", format!("c{n}")) }
        }),
        ("a number among the texts", |n| {
            doc(n).with("country", if n % 2 == 0 { Value::from("ES") } else { Value::Int64(n) })
        }),
    ];
    for (what, shape) in shapes {
        let docs = rows(shape);
        let mut builder = ColumnsBuilder::default();
        for bytes in &docs {
            builder.add(RawDoc::from_bytes(bytes).unwrap());
        }
        let payload = builder.finish().expect("a column block");
        let view = ColumnsView::checked(&payload).unwrap();
        let mut by_columns = BatchDecoder::new(source.schema(), Some(&projection));
        by_columns.push_columns(&view).unwrap();
        let mut by_rows = BatchDecoder::new(source.schema(), Some(&projection));
        for bytes in &docs {
            by_rows.push_stored_row(bytes).unwrap();
        }
        assert_eq!(by_columns.mismatches(), by_rows.mismatches(), "{what}");
        let (by_columns, by_rows) = (by_columns.finish().unwrap(), by_rows.finish().unwrap());
        assert_eq!(by_columns, by_rows, "{what}");
        let countries = by_columns.column(0).as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!(countries.len(), 41, "{what}");
    }
}

fn decoder_mismatches(source: &CollectionSource, view: &ColumnsView<'_>) -> u64 {
    let mut decoder = BatchDecoder::new(source.schema(), None);
    let _ = decoder.push_columns(view);
    decoder.mismatches()
}

#[test]
fn a_block_of_columns_cannot_give_the_whole_document() {
    let mut builder = ColumnsBuilder::default();
    let bytes = doc(1).to_bytes().unwrap();
    builder.add(RawDoc::from_bytes(&bytes).unwrap());
    let payload = builder.finish().unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["total", "_doc"]);
    assert!(!scan_request(&source, Some(&projection), &[], None).columns_serve);
    let mut decoder = BatchDecoder::new(source.schema(), Some(&projection));
    assert!(matches!(decoder.push_columns(&view), Err(SourceError::WholeDocument)));
}

#[test]
fn a_document_is_read_against_the_schema_and_a_value_that_does_not_fit_is_null() {
    let source = source(TableKind::Collection);
    let mut decoder = BatchDecoder::new(source.schema(), None);
    let good = doc(2).to_bytes().unwrap();
    let odd = Document::new()
        .with("_id", Value::ObjectId([9; 12]))
        .with("total", "many")
        .with("price", 3_i32)
        .with("country", 15_i64)
        .with("paid", Value::Null)
        .to_bytes()
        .unwrap();
    decoder.push_row(&good).unwrap();
    decoder.push_row(&odd).unwrap();
    let batch = decoder.finish().unwrap();
    assert_eq!(batch.num_rows(), 2);
    // `_id` first and `_doc` last, always.
    assert_eq!(batch.schema().field(0).name(), "_id");
    let last = batch.num_columns() - 1;
    assert_eq!(batch.schema().field(last).name(), "_doc");
    let docs = batch.column(last).as_any().downcast_ref::<BinaryArray>().unwrap();
    assert_eq!(docs.value(1), odd.as_slice());
    assert_eq!(int64(batch.column(1).as_ref()), vec![Some(2), None]);
    let prices = batch.column(2).as_any().downcast_ref::<Float64Array>().unwrap();
    assert_eq!(prices.value(1), 3.0);
    // A number in a text column is its text; a missing field and a null are both NULL and do not count.
    let countries = batch.column(3).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(countries.value(1), "15");
    let paid = batch.column(4).as_any().downcast_ref::<BooleanArray>().unwrap();
    assert!(paid.is_null(1));
    assert!(batch.column(5).is_null(1));
    assert_eq!(decoder.mismatches(), 1);
}

/// A document the node stored is read by its frame alone (025 FR-030): the same columns as the validated way give,
/// without the walk that checks every field first; a frame that does not hold is still refused.
#[test]
fn a_stored_document_gives_the_same_columns_without_being_validated_first() {
    let source = source(TableKind::Collection);
    let rows: Vec<Vec<u8>> = (1..=3).map(|n| doc(n).to_bytes().unwrap()).collect();
    let mut validated = BatchDecoder::new(source.schema(), None);
    let mut stored = BatchDecoder::new(source.schema(), None);
    for row in &rows {
        validated.push_row(row).unwrap();
        stored.push_stored_row(row).unwrap();
    }
    assert_eq!(stored.rows(), 3);
    assert_eq!(stored.finish().unwrap(), validated.finish().unwrap());
    // A length that is not that of the bytes, and bytes that do not end in 00.
    let mut short = rows[0].clone();
    short.truncate(short.len() - 1);
    let mut open = rows[0].clone();
    *open.last_mut().unwrap() = 1;
    for bad in [&short, &open, &Vec::new()] {
        let mut decoder = BatchDecoder::new(source.schema(), None);
        assert!(matches!(decoder.push_stored_row(bad), Err(SourceError::BadDocument)));
        assert_eq!(decoder.rows(), 0);
    }
    // The validated way still walks the document: a field name that is not UTF-8 is refused there.
    let mut bad_name = Document::new().with("ab", 1_i64).to_bytes().unwrap();
    let at = bad_name.iter().position(|b| *b == b'a').unwrap();
    bad_name[at] = 0xFF;
    let mut decoder = BatchDecoder::new(source.schema(), None);
    assert!(matches!(decoder.push_row(&bad_name), Err(SourceError::BadDocument)));
}

#[test]
fn subdocuments_arrays_decimals_and_binaries_take_their_types() {
    let address = Fields::from(vec![Field::new("city", DataType::Utf8, true)]);
    let schema = SqlSchema::new(
        vec![
            Field::new("address", DataType::Struct(address), true),
            Field::new("tags", DataType::new_list(DataType::Int64, true), true),
            Field::new("amount", DataType::Decimal128(38, 2), true),
            Field::new("blob", DataType::Binary, true),
        ],
        Source::Declared,
    );
    let source = CollectionSource::new(
        TableName::new("shop", "things"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    );
    let decimal = |text: &str| Value::Decimal128(text.parse().expect("a decimal"));
    let first = Document::new()
        .with("_id", Value::ObjectId([1; 12]))
        .with("address", Document::new().with("city", "Madrid"))
        .with("tags", Value::Array(vec![Value::Int32(1), Value::Int64(2)]))
        .with("amount", decimal("12.5"))
        .with("blob", Value::Binary { subtype: 0, bytes: vec![1, 2] })
        .to_bytes()
        .unwrap();
    let second = Document::new()
        .with("_id", Value::ObjectId([2; 12]))
        .with("tags", Value::Array(vec![Value::String("x".into())]))
        .with("amount", decimal("0.125"))
        .to_bytes()
        .unwrap();
    let mut decoder = BatchDecoder::new(source.schema(), None);
    decoder.push_row(&first).unwrap();
    decoder.push_row(&second).unwrap();
    let batch = decoder.finish().unwrap();
    let address = batch.column(1).as_any().downcast_ref::<StructArray>().unwrap();
    let cities = address.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(cities.value(0), "Madrid");
    assert!(address.is_null(1));
    let tags = batch.column(2).as_any().downcast_ref::<ListArray>().unwrap();
    assert_eq!(int64(tags.value(0).as_ref()), vec![Some(1), Some(2)]);
    assert_eq!(int64(tags.value(1).as_ref()), vec![None]);
    let amounts = batch.column(3).as_any().downcast_ref::<Decimal128Array>().unwrap();
    assert_eq!(amounts.value(0), 1250);
    // Three decimal places do not fit a scale of two: NULL, and it counts with the string in the list.
    assert!(amounts.is_null(1));
    let blobs = batch.column(4).as_any().downcast_ref::<BinaryArray>().unwrap();
    assert_eq!(blobs.value(0), &[1, 2]);
    assert_eq!(decoder.mismatches(), 2);
}

#[test]
fn the_projection_and_the_limit_go_down_to_the_scan() {
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["country", "total"]);
    let request = scan_request(&source, Some(&projection), &[], Some(10));
    assert_eq!(request.fields, vec!["country".to_owned(), "total".to_owned()]);
    assert_eq!(request.limit, Some(10));
    assert!(request.columns_serve);
    assert!(request.prefilter.is_none());
    // Without projection every field is read, and the whole document with them.
    let all = scan_request(&source, None, &[], None);
    assert!(all.fields.contains(&"_id".to_owned()));
    assert!(!all.columns_serve);
}

#[test]
fn the_common_part_of_the_filter_is_evaluated_on_the_documents_bytes() {
    let source = source(TableKind::Collection);
    let filters = vec![
        col("total").gt(lit(5_i64)),
        col("paid").eq(lit(true)),
        col("country").eq(lit("ES")),
        col("price").is_null(),
    ];
    let projection = index_of(&source, &["total"]);
    let request = scan_request(&source, Some(&projection), &filters, None);
    let prefilter = request.prefilter.expect("a filter on the bytes");
    let and = match prefilter.get("$and") {
        Some(Value::Array(parts)) => parts.clone(),
        other => panic!("$and expected, got {other:?}"),
    };
    assert_eq!(and.len(), 3, "{and:?}");
    assert_eq!(
        and[0],
        Value::Document(Document::new().with("total", Document::new().with("$gt", 5_i64)))
    );
    // Text: a number in the column is compared as its text in SQL, so the bytes keep every value that is not one.
    let Value::Document(text) = &and[2] else { panic!("a document") };
    assert!(text.get("$or").is_some(), "{text:?}");
    // The fields of the filter are read too, for SQL to apply it again.
    assert_eq!(
        request.fields,
        vec!["total".to_owned(), "paid".to_owned(), "country".to_owned(), "price".to_owned()]
    );
}

#[test]
fn the_filter_is_applied_again_with_the_comparison_of_sql() {
    let source = source(TableKind::Collection);
    let gt = col("total").gt(lit(5_i64));
    let sum = (col("total") + col("price")).gt(lit(1.0));
    let null =
        col("total").eq(Expr::Literal(teseladb_sqlplan::common::ScalarValue::Int64(None), None));
    let answers = source.supports_filters_pushdown(&[&gt, &sum, &null]).unwrap();
    assert_eq!(
        answers,
        vec![
            TableProviderFilterPushDown::Inexact,
            TableProviderFilterPushDown::Unsupported,
            TableProviderFilterPushDown::Unsupported,
        ]
    );
}

#[test]
fn a_view_is_read_by_its_pipeline_and_whole_documents() {
    let pipeline = vec![Document::new().with("$match", Document::new().with("paid", true))];
    let view = source(TableKind::View { on: "orders".into(), pipeline: pipeline.clone() });
    let projection = index_of(&view, &["total"]);
    let request = scan_request(&view, Some(&projection), &[col("total").gt(lit(1_i64))], None);
    assert_eq!(request.pipeline.as_deref(), Some(pipeline.as_slice()));
    assert!(!request.columns_serve);
    assert!(request.prefilter.is_some());
    assert_eq!(view.table_type(), teseladb_sqlplan::expr::TableType::View);
}

fn people() -> CollectionSource {
    let address = Fields::from(vec![
        Field::new("city", DataType::Utf8, true),
        Field::new("zip", DataType::Int64, true),
    ]);
    let schema = SqlSchema::new(
        vec![
            Field::new("name", DataType::Utf8, true),
            Field::new("address", DataType::Struct(address), true),
        ],
        Source::Declared,
    );
    CollectionSource::new(
        TableName::new("crm", "people"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    )
}

fn person(n: i64) -> Vec<u8> {
    let long_name = format!("{}-{}", "a long name ".repeat(8), n % 2);
    let mut doc =
        Document::new().with("_id", Value::ObjectId([n as u8; 12])).with("name", long_name);
    if n != 3 {
        doc = doc.with(
            "address",
            Document::new().with("city", if n % 2 == 0 { "Madrid" } else { "Lyon" }).with("zip", n),
        );
    }
    doc.to_bytes().unwrap()
}

fn people_block(pieces: Pieces) -> Vec<u8> {
    let mut builder = ColumnsBuilder::with_pieces(pieces);
    for n in 0..5 {
        builder.add(RawDoc::from_bytes(&person(n)).unwrap());
    }
    builder.finish().expect("a column block")
}

#[test]
fn a_subdocument_comes_from_the_columns_of_its_nested_paths_when_the_piece_is_in() {
    let people = people();
    let projection = index_of(&people, &["_id", "address"]);
    // Without the piece the subdocument needs the documents.
    let without = scan_request(&people, Some(&projection), &[], None);
    assert!(!without.columns_serve);
    let people = people.with_pieces(Pieces { nested: true, ..Pieces::NONE });
    let request = scan_request(&people, Some(&projection), &[], None);
    assert!(request.columns_serve, "{request:?}");
    assert_eq!(
        request.fields,
        vec!["_id".to_owned(), path_key(&["address", "city"]), path_key(&["address", "zip"])]
    );
    let payload = people_block(Pieces { nested: true, ..Pieces::NONE });
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.has_all(&request.fields));
    let mut decoder = BatchDecoder::new(people.schema(), Some(&projection));
    decoder.push_columns(&view).unwrap();
    let from_columns = decoder.finish().unwrap();
    // The same batch as reading the documents.
    let mut rows = BatchDecoder::new(people.schema(), Some(&projection));
    for n in 0..5 {
        rows.push_row(&person(n)).unwrap();
    }
    let from_rows = rows.finish().unwrap();
    assert_eq!(from_columns, from_rows);
    let address = from_columns.column(1).as_any().downcast_ref::<StructArray>().unwrap();
    assert!(address.is_null(3), "a document without the subdocument gives NULL");
    let cities = address.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(cities.value(4), "Madrid");
}

#[test]
fn a_string_with_a_dictionary_comes_from_its_block_without_reading_documents() {
    let people = people();
    let projection = index_of(&people, &["name"]);
    let request = scan_request(&people, Some(&projection), &[], None);
    assert!(request.columns_serve);
    let payload = people_block(Pieces { dictionary: true, ..Pieces::NONE });
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.pieces().dictionary, "the long strings have a dictionary");
    let mut decoder = BatchDecoder::new(people.schema(), Some(&projection));
    decoder.push_columns(&view).unwrap();
    let batch = decoder.finish().unwrap();
    let names = batch.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    assert!(names.value(0).ends_with("-0") && names.value(1).ends_with("-1"));
    assert_eq!(names.len(), 5);
}

#[test]
fn a_block_without_the_column_of_a_field_is_refused_rather_than_read_as_null() {
    let people = people();
    let projection = index_of(&people, &["address"]);
    // A block written without nested paths keeps no column for the subdocument.
    let payload = people_block(Pieces::NONE);
    let view = ColumnsView::parse(&payload).unwrap();
    let mut decoder = BatchDecoder::new(people.schema(), Some(&projection));
    assert!(matches!(decoder.push_columns(&view), Err(SourceError::NoColumn(_))));
}

#[test]
fn a_time_series_is_read_by_its_measurements() {
    let series = source(TableKind::TimeSeries {
        time_field: "at".into(),
        meta_field: Some("country".into()),
    });
    let request = scan_request(&series, None, &[], None);
    assert_eq!(request.unpack, Some(("at".to_owned(), Some("country".to_owned()))));
    assert!(!request.columns_serve);
}

#[test]
fn a_filter_on_a_field_whose_name_is_a_path_or_an_operator_stays_out_of_the_bytes() {
    let schema = SqlSchema::new(
        vec![
            Field::new("a.b", DataType::Int64, true),
            Field::new("$x", DataType::Int64, true),
            Field::new("n", DataType::Int64, true),
        ],
        Source::Declared,
    );
    let source = CollectionSource::new(
        TableName::new("shop", "odd"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    );
    let dotted = teseladb_sqlplan::expr::ident("a.b").eq(lit(1_i64));
    let dollar = teseladb_sqlplan::expr::ident("$x").eq(lit(1_i64));
    let plain = col("n").eq(lit(1_i64));
    let answers = source.supports_filters_pushdown(&[&dotted, &dollar, &plain]).unwrap();
    assert_eq!(
        answers,
        vec![
            TableProviderFilterPushDown::Unsupported,
            TableProviderFilterPushDown::Unsupported,
            TableProviderFilterPushDown::Inexact,
        ]
    );
    let request = scan_request(&source, None, &[dotted, dollar], None);
    assert_eq!(request.prefilter, None);
}

#[test]
fn a_filter_on_a_double_column_goes_to_the_bytes_widened_to_what_sql_keeps() {
    // `price > 5` keeps a NaN in SQL, `price < 0` keeps -0 and `price = 2^53` keeps the integer 2^53 + 1: the
    // filter on the bytes lets each through (the differential test is in the wire crate, against the stored filter).
    let source = source(TableKind::Collection);
    let two_53 = 9_007_199_254_740_992.0_f64;
    let price = |ops: Document| Value::Document(Document::new().with("price", ops));
    let nan = price(Document::new().with("$eq", f64::NAN));
    for (filter, expected) in [
        (
            col("price").gt(lit(5.0_f64)),
            Document::new()
                .with("$or", vec![price(Document::new().with("$gt", 5.0_f64)), nan.clone()]),
        ),
        (
            col("price").lt(lit(0.0_f64)),
            Document::new()
                .with("$or", vec![price(Document::new().with("$lte", 0.0_f64)), nan.clone()]),
        ),
        (
            col("price").eq(lit(two_53)),
            Document::new().with(
                "price",
                Document::new().with("$gt", two_53.next_down()).with("$lt", two_53.next_up()),
            ),
        ),
    ] {
        let answers = source.supports_filters_pushdown(&[&filter]).unwrap();
        assert_eq!(answers, vec![TableProviderFilterPushDown::Inexact]);
        let prefilter = scan_request(&source, None, std::slice::from_ref(&filter), None).prefilter;
        // NaN is not equal to itself as a value of Rust: compare the bytes.
        assert_eq!(
            prefilter.map(|p| p.to_bytes().unwrap()),
            Some(expected.to_bytes().unwrap()),
            "{filter}"
        );
    }
    // Not finite, or `<>`: not sent.
    for filter in [col("price").gt(lit(f64::INFINITY)), col("price").not_eq(lit(1.0_f64))] {
        assert_eq!(scan_request(&source, None, &[filter], None).prefilter, None);
    }
}

/// 025 FR-052: a bound of a dynamic filter on a column becomes the query filter a conjunct of the plan's filter with
/// the same bound would: the same zone maps rule out the same blocks, and nothing SQL keeps is left out.
#[test]
fn a_bound_of_a_dynamic_filter_is_the_query_filter_of_the_same_comparison() {
    use teseladb_sql::source::bound_prefilter;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::Operator;

    let source = source(TableKind::Collection);
    let schema = source.schema();
    for (filter, column, op, value) in [
        (col("total").gt_eq(lit(3_i64)), "total", Operator::GtEq, ScalarValue::Int64(Some(3))),
        (col("total").lt_eq(lit(9_i64)), "total", Operator::LtEq, ScalarValue::Int64(Some(9))),
        (
            col("price").lt_eq(lit(2.5_f64)),
            "price",
            Operator::LtEq,
            ScalarValue::Float64(Some(2.5)),
        ),
        (
            col("country").gt_eq(lit("ES")),
            "country",
            Operator::GtEq,
            ScalarValue::Utf8(Some("ES".into())),
        ),
    ] {
        let planned = scan_request(&source, None, std::slice::from_ref(&filter), None).prefilter;
        let bound = bound_prefilter(&schema, column, op, &value);
        assert_eq!(
            bound.map(|p| p.to_bytes().unwrap()),
            planned.map(|p| p.to_bytes().unwrap()),
            "{filter}"
        );
    }
    // A NULL bound, a column the table lacks and `_doc` send nothing.
    assert_eq!(bound_prefilter(&schema, "total", Operator::GtEq, &ScalarValue::Int64(None)), None);
    assert_eq!(
        bound_prefilter(&schema, "missing", Operator::GtEq, &ScalarValue::Int64(Some(1))),
        None
    );
    assert_eq!(
        bound_prefilter(&schema, "_doc", Operator::GtEq, &ScalarValue::Int64(Some(1))),
        None
    );
}

/// 025 FR-067: a fragment's filter rules out the archived files by the conjuncts it can send, each the query filter
/// of its comparison; the others are left out, so it keeps more, never fewer.
#[test]
fn a_fragment_s_filter_sends_the_comparisons_of_its_conjuncts_with_literals() {
    use teseladb_sql::source::{bound_prefilter, fragment_prefilter};
    use teseladb_sqlexec::fragment::{ExprSpec, Literal};
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::Operator;

    let source = source(TableKind::Collection);
    let schema = source.schema();
    let call = |name: &str, args: Vec<ExprSpec>| ExprSpec::Call { name: name.into(), args };
    let total = || ExprSpec::Column("total".into());
    let three = || ExprSpec::Literal(Literal::Int64(3));
    let ge = call("$>=", vec![total(), three()]);
    let want = bound_prefilter(&schema, "total", Operator::GtEq, &ScalarValue::Int64(Some(3)));
    assert_eq!(fragment_prefilter(&schema, &ge), want);
    // The literal first: the comparison turned around.
    let le = call("$<=", vec![three(), total()]);
    assert_eq!(fragment_prefilter(&schema, &le), want);
    // A conjunct it cannot send is left out; two it can are joined.
    let other = call("$like", vec![ExprSpec::Column("country".into())]);
    let both = call("$AND", vec![ge.clone(), call("$AND", vec![other.clone(), ge.clone()])]);
    let joined = fragment_prefilter(&schema, &both).expect("two conjuncts");
    assert!(matches!(joined.get("$and"), Some(Value::Array(parts)) if parts.len() == 2));
    assert_eq!(fragment_prefilter(&schema, &other), None);
    let null = call("$=", vec![total(), ExprSpec::Literal(Literal::Null)]);
    assert_eq!(fragment_prefilter(&schema, &null), None);
    // A conjunct that is no call, such as a column of booleans alone, sends nothing.
    assert_eq!(fragment_prefilter(&schema, &ExprSpec::Column("paid".into())), None);
}

#[test]
fn each_error_of_a_scan_says_what_went_wrong() {
    assert_eq!(SourceError::WholeDocument.to_string(), "a column block has no whole document");
    assert_eq!(
        SourceError::NoColumn("a.b".into()).to_string(),
        "a column block has no column for \"a.b\""
    );
    assert_eq!(SourceError::BadDocument.to_string(), "a stored document is not BSON");
    assert_eq!(SourceError::Batch("why".into()).to_string(), "the rows do not make a batch: why");
}

#[test]
fn a_value_missing_from_a_column_that_holds_no_null_fails_the_batch() {
    let schema = Rc::new(teseladb_columns::datatypes::Schema::new(vec![Field::new(
        "n",
        DataType::Int64,
        false,
    )]));
    let mut decoder = BatchDecoder::new(schema, None);
    decoder.push_row(&Document::new().with("n", 1_i64).to_bytes().unwrap()).unwrap();
    decoder.push_row(&Document::new().with("m", 2_i64).to_bytes().unwrap()).unwrap();
    assert_eq!(decoder.rows(), 2);
    assert!(matches!(decoder.finish(), Err(SourceError::Batch(_))));
    assert_eq!(decoder.rows(), 0, "the decoder starts again empty");
}

#[test]
fn an_element_that_does_not_fit_a_list_whose_elements_hold_no_null_fails_the_batch() {
    let element = Field::new("item", DataType::Int64, false);
    let schema = Rc::new(teseladb_columns::datatypes::Schema::new(vec![Field::new(
        "tags",
        DataType::List(Rc::new(element)),
        true,
    )]));
    let mut decoder = BatchDecoder::new(schema, None);
    let tags = Value::Array(vec![Value::Int64(1), Value::String("x".into())]);
    decoder.push_row(&Document::new().with("tags", tags).to_bytes().unwrap()).unwrap();
    assert_eq!(decoder.mismatches(), 0);
    assert!(matches!(decoder.finish(), Err(SourceError::Batch(_))));
    assert_eq!(decoder.mismatches(), 1, "the text among numbers did not fit");
}

#[test]
fn a_block_of_columns_cannot_give_an_array() {
    let schema = Rc::new(teseladb_columns::datatypes::Schema::new(vec![Field::new(
        "tags",
        DataType::new_list(DataType::Utf8, true),
        true,
    )]));
    let payload = people_block(Pieces::NONE);
    let view = ColumnsView::parse(&payload).unwrap();
    let mut decoder = BatchDecoder::new(schema, None);
    assert_eq!(decoder.push_columns(&view), Err(SourceError::NoColumn("tags".into())));
    assert_eq!(decoder.rows(), 0);
}

#[test]
fn a_source_tells_its_table_and_what_it_reads() {
    let series = source(TableKind::TimeSeries { time_field: "at".into(), meta_field: None });
    assert_eq!(series.table(), &TableName::new("shop", "orders"));
    assert_eq!(series.kind(), &TableKind::TimeSeries { time_field: "at".into(), meta_field: None });
    assert_eq!(series.table_type(), teseladb_sqlplan::expr::TableType::Base);
}

#[test]
fn a_double_bound_above_zero_takes_both_zeros_and_one_below_a_number_is_strict() {
    use teseladb_sql::source::bound_prefilter;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::Operator;

    let source = source(TableKind::Collection);
    let schema = source.schema();
    let price = |ops: Document| Value::Document(Document::new().with("price", ops));
    let nan = price(Document::new().with("$eq", f64::NAN));
    let bytes = |d: Option<Document>| d.map(|d| d.to_bytes().unwrap());
    let above_zero =
        bound_prefilter(&schema, "price", Operator::Gt, &ScalarValue::Float64(Some(0.0)));
    let want = Document::new()
        .with("$or", vec![price(Document::new().with("$gte", 0.0_f64)), nan.clone()]);
    assert_eq!(bytes(above_zero), bytes(Some(want)));
    let below_two =
        bound_prefilter(&schema, "price", Operator::Lt, &ScalarValue::Float64(Some(2.0)));
    let want = Document::new().with("$or", vec![price(Document::new().with("$lt", 2.0_f64)), nan]);
    assert_eq!(bytes(below_two), bytes(Some(want)));
    // A bound of another type on a double column sends nothing.
    assert_eq!(bound_prefilter(&schema, "price", Operator::Gt, &ScalarValue::Int64(Some(1))), None);
}

#[test]
fn a_filter_on_a_column_the_table_lacks_reads_no_field_for_it() {
    let source = source(TableKind::Collection);
    let projection = index_of(&source, &["total"]);
    let filter = col("missing").gt(lit(1_i64));
    let request = scan_request(&source, Some(&projection), &[filter], None);
    assert_eq!(request.fields, vec!["total".to_owned()]);
    assert!(request.columns_serve);
}

#[test]
fn a_subdocument_with_an_array_or_too_deep_is_read_from_the_documents() {
    use teseladb_keys::columns::MAX_DEPTH;
    let pieces = Pieces { nested: true, ..Pieces::NONE };
    let with_list = Fields::from(vec![
        Field::new("city", DataType::Utf8, true),
        Field::new("tags", DataType::new_list(DataType::Utf8, true), true),
    ]);
    let mut deep = DataType::Int64;
    for level in 0..=MAX_DEPTH {
        deep = DataType::Struct(Fields::from(vec![Field::new(format!("l{level}"), deep, true)]));
    }
    let schema = SqlSchema::new(
        vec![
            Field::new("address", DataType::Struct(with_list), true),
            Field::new("deep", deep, true),
        ],
        Source::Declared,
    );
    let source = CollectionSource::new(
        TableName::new("crm", "people"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    )
    .with_pieces(pieces);
    for name in ["address", "deep"] {
        let projection = index_of(&source, &[name]);
        let request = scan_request(&source, Some(&projection), &[], None);
        assert_eq!(request.fields, vec![name.to_owned()], "{name}");
        assert!(!request.columns_serve, "{name}");
    }
}
