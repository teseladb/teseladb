//! The three paths the rows of a table take (025 FR-020, FR-021): a document read against the schema, the column
//! block of a compacted data block and an archived Parquet file. The same documents give the same values on all
//! three, and a value that does not fit its column is NULL on each, never a failed batch.

mod archive_support;

use std::collections::HashMap;
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{
    Array, BinaryArray, FixedSizeBinaryArray, Float64Array, Int64Array, RecordBatch, StructArray,
};
use teseladb_columns::compute::concat_batches;
use teseladb_columns::datatypes::{DataType, Field, Fields, SchemaRef};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_sql::archive::ArchiveScan;
use teseladb_sql::archive::file::{ArchiveRow, FileLayout, write_file};
use teseladb_sql::schema::{DOC_COLUMN, Source, SqlSchema};
use teseladb_sql::source::BatchDecoder;

use archive_support::{header, key, read_of, run};

/// The table of `columns`, `_id` first and `_doc` last.
fn table(columns: Vec<Field>) -> SchemaRef {
    Rc::new(SqlSchema::new(columns, Source::Declared).table_schema())
}

/// The indexes of every column of `table` but `_doc`, which a column block never gives.
fn without_doc(table: &SchemaRef) -> Vec<usize> {
    (0..table.fields().len()).filter(|&i| table.field(i).name() != DOC_COLUMN).collect()
}

/// The documents read one by one against the schema, and the values that did not fit.
fn from_rows(table: &SchemaRef, docs: &[Vec<u8>]) -> (RecordBatch, u64) {
    let mut decoder = BatchDecoder::new(Rc::clone(table), None);
    for doc in docs {
        decoder.push_row(doc).expect("a document");
    }
    let batch = decoder.finish().expect("a batch of documents");
    (batch, decoder.mismatches())
}

/// The documents as the column block of one compacted data block, written with every piece of FR-058, without
/// `_doc`; `None` when the block keeps no column for a field of the table (the scan reads the documents then).
fn from_columns(table: &SchemaRef, docs: &[Vec<u8>]) -> Option<RecordBatch> {
    let mut builder = ColumnsBuilder::with_pieces(Pieces::ALL);
    for doc in docs {
        builder.add(RawDoc::from_bytes(doc).expect("BSON"));
    }
    let payload = builder.finish()?;
    let view = ColumnsView::parse(&payload).expect("a column block");
    let mut decoder = BatchDecoder::new(Rc::clone(table), Some(&without_doc(table)));
    decoder.push_columns(&view).ok()?;
    Some(decoder.finish().expect("a batch of columns"))
}

/// The documents written to an archive file and read back by the scan of the cold tier, in the file's order (the
/// documents have no `createdAt`, so the order of their `_id`).
fn from_archive(table: &SchemaRef, docs: &[Vec<u8>]) -> RecordBatch {
    let rows: Vec<ArchiveRow> = docs
        .iter()
        .enumerate()
        .map(|(i, doc)| ArchiveRow { key: key(i as i64), doc: doc.clone() })
        .collect();
    let layout = FileLayout { row_group_rows: 64, page_rows: 16 };
    let file = write_file(table, &header(), rows, layout).expect("an archive file");
    let store = HashMap::from([("file".to_owned(), file.bytes.clone())]);
    let read = read_of("file", file.bytes.len(), (b"k", b"l"));
    let out = run(ArchiveScan::new(vec![read], Rc::clone(table), None, None), &store);
    assert_eq!(out.error, None, "the archive scan failed");
    concat_batches(table, &out.batches).expect("the archive's batches")
}

/// Asserts that the three paths give the same batch: the documents', the column block's (when it serves the table)
/// and the archive's. Gives the documents' batch.
fn same_on_every_path(table: &SchemaRef, docs: &[Vec<u8>], columns_serve: bool) -> RecordBatch {
    let (rows, _) = from_rows(table, docs);
    let columns = from_columns(table, docs);
    assert_eq!(columns.is_some(), columns_serve, "whether the column block serves the table");
    if let Some(columns) = columns {
        assert_eq!(columns, rows.project(&without_doc(table)).unwrap(), "documents and columns");
    }
    assert_eq!(from_archive(table, docs), rows, "documents and archive");
    rows
}

fn int64s(batch: &RecordBatch, name: &str) -> Vec<Option<i64>> {
    let column = batch.column_by_name(name).expect("a column");
    column.as_any().downcast_ref::<Int64Array>().expect("Int64").iter().collect()
}

fn id_field() -> Field {
    Field::new("_id", DataType::Int64, true)
}

#[test]
fn a_field_name_with_a_dot_is_a_name_on_every_path_not_a_path_into_a_subdocument() {
    let schema = table(vec![
        id_field(),
        Field::new("a.b", DataType::Int64, true),
        Field::new(
            "a",
            DataType::Struct(Fields::from(vec![Field::new("b", DataType::Int64, true)])),
            true,
        ),
    ]);
    let docs: Vec<Vec<u8>> = (0..4_i64)
        .map(|i| {
            Document::new()
                .with("_id", i)
                .with("a.b", i)
                .with("a", Document::new().with("b", 100 + i))
                .to_bytes()
                .unwrap()
        })
        .collect();
    let rows = same_on_every_path(&schema, &docs, true);
    assert_eq!(int64s(&rows, "a.b"), vec![Some(0), Some(1), Some(2), Some(3)]);
    let a = rows.column_by_name("a").unwrap().as_any().downcast_ref::<StructArray>().unwrap();
    let b = a.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(b.value(2), 102);
}

#[test]
fn a_subdocument_without_typed_fields_is_null_on_every_path() {
    let schema = table(vec![
        id_field(),
        Field::new("e", DataType::Struct(Fields::empty()), true),
        Field::new("n", DataType::Int64, true),
    ]);
    let docs: Vec<Vec<u8>> = (0..3_i64)
        .map(|i| Document::new().with("_id", i).with("e", Document::new()).with("n", i))
        .map(|d| d.to_bytes().unwrap())
        .collect();
    let rows = same_on_every_path(&schema, &docs, true);
    assert_eq!(rows.num_rows(), 3);
    assert_eq!(rows.column_by_name("e").unwrap().null_count(), 3);
    assert_eq!(int64s(&rows, "n"), vec![Some(0), Some(1), Some(2)]);
}

#[test]
fn an_id_that_does_not_fit_its_type_is_null_rather_than_failing_the_batch() {
    // Without `_id` among the columns the table takes it as an ObjectId; one document has a text there.
    let schema = table(vec![Field::new("n", DataType::Int64, true)]);
    let docs: Vec<Vec<u8>> = vec![
        Document::new().with("_id", Value::ObjectId([1; 12])).with("n", 1_i64),
        Document::new().with("_id", "text").with("n", 2_i64),
    ]
    .into_iter()
    .map(|d| d.to_bytes().unwrap())
    .collect();
    let (rows, mismatches) = from_rows(&schema, &docs);
    assert_eq!(mismatches, 1);
    let ids = rows.column(0).as_any().downcast_ref::<FixedSizeBinaryArray>().unwrap();
    assert_eq!(ids.value(0), &[1; 12]);
    assert!(ids.is_null(1));
    let columns = from_columns(&schema, &docs).expect("a column block");
    assert_eq!(columns, rows.project(&without_doc(&schema)).unwrap());
    // The archive keeps both documents (their order is that of their `_id`: a text before an ObjectId).
    let archived = from_archive(&schema, &docs);
    assert_eq!(archived.num_rows(), 2);
    assert_eq!(archived.column(0).null_count(), 1);
}

#[test]
fn a_field_named_doc_is_read_only_through_the_whole_document() {
    let samples = vec![Document::new().with("_id", 1_i64).with("_doc", "mine").with("n", 1_i64)];
    let sampled = teseladb_sql::infer::sample_schema(&samples);
    let schema = Rc::new(sampled.table_schema());
    let docs: Vec<Vec<u8>> = samples.iter().map(|d| d.to_bytes().unwrap()).collect();
    let named_doc: Vec<&Field> =
        schema.fields().iter().map(|f| &**f).filter(|f| f.name() == DOC_COLUMN).collect();
    assert_eq!(named_doc.len(), 1, "one `_doc`: {schema:?}");
    assert_eq!(named_doc[0].data_type(), &DataType::Binary);
    assert_eq!(schema.fields().last().map(|f| f.name().as_str()), Some(DOC_COLUMN));
    let rows = same_on_every_path(&schema, &docs, true);
    let whole = rows.column_by_name(DOC_COLUMN).unwrap();
    let whole = whole.as_any().downcast_ref::<BinaryArray>().unwrap();
    assert_eq!(whole.value(0), docs[0].as_slice());
}

#[test]
fn a_field_named_key_does_not_take_the_place_of_the_keys_of_an_archive_file() {
    for user_type in [DataType::Binary, DataType::Utf8] {
        let schema = table(vec![id_field(), Field::new("_key", user_type.clone(), true)]);
        let docs: Vec<Vec<u8>> = (0..3_i64)
            .map(|i| {
                let mine = match user_type {
                    DataType::Binary => Value::Binary { subtype: 0, bytes: b"zz".to_vec() },
                    _ => Value::String("zz".into()),
                };
                Document::new().with("_id", i).with("_key", mine).to_bytes().unwrap()
            })
            .collect();
        let rows = same_on_every_path(&schema, &docs, true);
        assert_eq!(rows.num_rows(), 3, "{user_type}");
    }
    // A filter on that field does not prune by the statistics of the keys.
    let schema = table(vec![id_field(), Field::new("_key", DataType::Utf8, true)]);
    let docs: Vec<Vec<u8>> = (0..3_i64)
        .map(|i| Document::new().with("_id", i).with("_key", "zz").to_bytes().unwrap())
        .collect();
    let rows: Vec<ArchiveRow> = docs
        .iter()
        .enumerate()
        .map(|(i, doc)| ArchiveRow { key: key(i as i64), doc: doc.clone() })
        .collect();
    let layout = FileLayout { row_group_rows: 64, page_rows: 16 };
    let file = write_file(&schema, &header(), rows, layout).expect("an archive file");
    let store = HashMap::from([("file".to_owned(), file.bytes.clone())]);
    let read = read_of("file", file.bytes.len(), (b"k", b"l"));
    let filter = Document::new().with("_key", Document::new().with("$eq", "zz"));
    let out = run(ArchiveScan::new(vec![read], Rc::clone(&schema), None, Some(filter)), &store);
    assert_eq!(out.error, None);
    assert_eq!(out.batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 3);
}

#[test]
fn numbers_of_several_types_with_a_decimal_widen_to_a_double_on_every_path() {
    let decimal = |text: &str| Value::Decimal128(text.parse().expect("a decimal"));
    let samples = vec![
        Document::new().with("_id", 0_i64).with("x", decimal("1.5")),
        Document::new().with("_id", 1_i64).with("x", 2_i32),
        Document::new().with("_id", 2_i64).with("x", 2.25_f64),
    ];
    let sampled = teseladb_sql::infer::sample_schema(&samples);
    let x = sampled.columns.iter().find(|f| f.name() == "x").expect("a column x");
    assert_eq!(x.data_type(), &DataType::Float64);
    let only = teseladb_sql::infer::sample_schema(&[Document::new().with("y", decimal("1.5"))]);
    assert_eq!(only.columns[0].data_type(), &DataType::Utf8, "decimals alone keep their digits");
    let schema = Rc::new(sampled.table_schema());
    let docs: Vec<Vec<u8>> = samples.iter().map(|d| d.to_bytes().unwrap()).collect();
    let (rows, mismatches) = from_rows(&schema, &docs);
    assert_eq!(mismatches, 0);
    let xs = rows.column_by_name("x").unwrap().as_any().downcast_ref::<Float64Array>().unwrap();
    assert_eq!(xs.iter().collect::<Vec<_>>(), vec![Some(1.5), Some(2.0), Some(2.25)]);
    same_on_every_path(&schema, &docs, true);
}
