//! The archive's files as other readers of the format see them (025 FR-062, contracts/archive.md, «Objetos»): each
//! test writes a file with the archive's writer, reads it back with the node's reader and checks the raw fields of its
//! footer that a reader of another product relies on.

mod archive_support;

use std::rc::Rc;

use archive_support as support;
use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, BinaryArray};
use teseladb_columns::datatypes::{DataType, Field, TimeUnit};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::{
    ArrowReaderOptions, ParquetRecordBatchReaderBuilder,
};
use teseladb_parquet::format::basic::{
    Compression, ConvertedType, LogicalType, TimeUnit as ParquetTimeUnit, Type as PhysicalType,
};
use teseladb_parquet::format::file::metadata::ParquetMetaData;
use teseladb_parquet::format::file::{MAX_VALUE_BYTES, SMALL_VALUES_PAGE_BYTES};
use teseladb_sql::archive::file::{
    ArchiveRow, CREATED_BY, Expected, FileLayout, check_file, key_rows, write_file,
};
use teseladb_sql::schema::{Source, SqlSchema};

/// The metadata of the file `bytes`, as the node's reader decodes its footer.
fn footer(bytes: &[u8]) -> std::rc::Rc<ParquetMetaData> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(bytes.to_vec())).unwrap();
    std::rc::Rc::clone(builder.metadata())
}

/// The type of a date's column (contracts/schema-catalog.md): milliseconds in UTC.
fn utc() -> DataType {
    DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
}

/// The index of the leaf column whose path is `path` (`a.b`, `tags.list.item`).
fn leaf(metadata: &ParquetMetaData, path: &str) -> usize {
    let schema = metadata.file_metadata().schema_descr();
    (0..schema.num_columns()).find(|&i| schema.column(i).path().string() == path).unwrap()
}

/// Document `i` with a value of each type that has a column.
fn typed_document(i: u8) -> Vec<u8> {
    Document::new()
        .with("_id", Value::ObjectId([i; 12]))
        .with("createdAt", Value::DateTime(i64::from(i) * support::DAY))
        .with("total", i64::from(i) * 7)
        .with("price", Value::Double(f64::from(i) / 4.0))
        .with("paid", Value::Boolean(i.is_multiple_of(2)))
        .with("country", Value::String(format!("country {i} with a long name to pass the bounds")))
        .with(
            "address",
            Value::Document(Document::new().with("city", Value::String("Lugo".into()))),
        )
        .with("tags", Value::Array(vec![Value::String("a".into()), Value::String("b".into())]))
        .to_bytes()
        .unwrap()
}

/// The index of the leaf column `name` of the file.
fn column(metadata: &ParquetMetaData, name: &str) -> usize {
    let schema = metadata.file_metadata().schema_descr();
    (0..schema.num_columns()).find(|&i| schema.column(i).name() == name).unwrap()
}

#[test]
fn a_document_larger_than_a_page_of_small_values_is_archived_and_read_back() {
    // A document over 8 MiB (the node stores up to 16 MiB): its `_doc` value cannot be cut across pages.
    let note = "x".repeat(SMALL_VALUES_PAGE_BYTES + (4 << 20));
    let large = Document::new()
        .with("_id", 1_i64)
        .with("createdAt", Value::DateTime(support::DAY))
        .with("note", Value::String(note))
        .to_bytes()
        .unwrap();
    assert!(large.len() > SMALL_VALUES_PAGE_BYTES && large.len() < MAX_VALUE_BYTES);
    let mut rows = support::rows(2..5);
    rows.push(ArchiveRow { key: support::key(1), doc: large.clone() });
    let schema = support::table(true);

    let written = write_file(&schema, &support::header(), rows, FileLayout::default()).unwrap();

    assert_eq!(check_file(&written.bytes, written.checksum).unwrap(), 4);
    let read = key_rows(&written.bytes, Expected { rows: 4, checksum: written.checksum }).unwrap();
    assert_eq!(read[0], (support::key(1), large));
    // Raw footer: the `_doc` chunk holds the whole document uncompressed.
    let metadata = footer(&written.bytes);
    let doc = metadata.row_group(0).column(column(&metadata, "_doc"));
    assert!(doc.uncompressed_size() as usize > SMALL_VALUES_PAGE_BYTES);
}

#[test]
fn decimals_of_every_scale_a_schema_admits_are_written_with_their_precision_and_scale() {
    // The boundaries the schema admits (0 and the precision, 38): sixteen bytes, DECIMAL(38, s) in the footer.
    let schema = Rc::new(
        SqlSchema::new(
            vec![
                Field::new("_id", DataType::Int64, false),
                Field::new("createdAt", utc(), true),
                Field::new("whole", DataType::Decimal128(38, 0), true),
                Field::new("fraction", DataType::Decimal128(38, 38), true),
            ],
            Source::Declared,
        )
        .table_schema(),
    );

    let written =
        write_file(&schema, &support::header(), support::rows(0..20), FileLayout::default())
            .unwrap();

    assert_eq!(check_file(&written.bytes, written.checksum).unwrap(), 20);
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(Bytes::from(written.bytes.clone())).unwrap();
    let metadata = std::rc::Rc::clone(builder.metadata());
    let descr = metadata.file_metadata().schema_descr();
    for (name, scale) in [("whole", 0), ("fraction", 38)] {
        let leaf = descr.column(column(&metadata, name));
        assert_eq!(leaf.physical_type(), PhysicalType::FIXED_LEN_BYTE_ARRAY, "{name}");
        assert_eq!(leaf.type_length(), 16, "{name}");
        assert_eq!((leaf.type_precision(), leaf.type_scale()), (38, scale), "{name}");
        assert_eq!(leaf.logical_type_ref(), Some(&LogicalType::decimal(scale, 38)), "{name}");
        assert_eq!(leaf.converted_type(), ConvertedType::DECIMAL, "{name}");
        let read = builder.schema().field_with_name(name).unwrap().data_type().clone();
        assert_eq!(read, DataType::Decimal128(38, i8::try_from(scale).unwrap()), "{name}");
    }
}

#[test]
fn a_file_s_footer_says_what_other_readers_of_the_format_need() {
    let schema = Rc::new(
        SqlSchema::new(
            vec![
                Field::new("_id", DataType::FixedSizeBinary(12), false),
                Field::new("createdAt", utc(), true),
                Field::new("total", DataType::Int64, true),
                Field::new("price", DataType::Float64, true),
                Field::new("paid", DataType::Boolean, true),
                Field::new("country", DataType::Utf8, true),
                Field::new(
                    "address",
                    DataType::Struct(vec![Field::new("city", DataType::Utf8, true)].into()),
                    true,
                ),
                Field::new("tags", DataType::new_list(DataType::Utf8, true), true),
            ],
            Source::Declared,
        )
        .table_schema(),
    );
    let rows: Vec<ArchiveRow> = (1..=30)
        .map(|i| ArchiveRow { key: support::key(i64::from(i)), doc: typed_document(i) })
        .collect();

    let written = write_file(&schema, &support::header(), rows, FileLayout::default()).unwrap();

    assert_eq!(check_file(&written.bytes, written.checksum).unwrap(), 30);
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(Bytes::from(written.bytes.clone())).unwrap();
    // The node's reader gives the table's types back, the date in milliseconds in UTC.
    assert_eq!(builder.schema().field_with_name("createdAt").unwrap().data_type(), &utc());
    let metadata = Rc::clone(builder.metadata());
    let file = metadata.file_metadata();
    // The file names its own writer, not the product its format code came from.
    assert_eq!(file.created_by(), Some(CREATED_BY));
    assert!(CREATED_BY.starts_with("teseladb version "));
    // Key-value metadata: the schema of the columns and the archive's own keys, nothing else.
    let keys: Vec<&str> =
        file.key_value_metadata().unwrap().iter().map(|kv| kv.key.as_str()).collect();
    assert!(keys.iter().all(|k| *k == "ARROW:schema" || k.starts_with("teseladb.")), "{keys:?}");
    for key in ["teseladb.mark", "teseladb.span", "teseladb.collection", "teseladb.checksum"] {
        assert!(keys.contains(&key), "{key} in {keys:?}");
    }
    // Every column has its order, so readers trust the min and max of the new statistics.
    assert_eq!(file.column_orders().map(Vec::len), Some(file.schema_descr().num_columns()));

    let descr = file.schema_descr();
    let string = Some(LogicalType::String);
    let millis = Some(LogicalType::timestamp(true, ParquetTimeUnit::MILLIS));
    for (path, physical, logical, converted, def, rep) in [
        ("_id", PhysicalType::FIXED_LEN_BYTE_ARRAY, None, ConvertedType::NONE, None, 0),
        ("createdAt", PhysicalType::INT64, millis, ConvertedType::TIMESTAMP_MILLIS, Some(1), 0),
        ("total", PhysicalType::INT64, None, ConvertedType::NONE, Some(1), 0),
        ("price", PhysicalType::DOUBLE, None, ConvertedType::NONE, Some(1), 0),
        ("paid", PhysicalType::BOOLEAN, None, ConvertedType::NONE, Some(1), 0),
        ("country", PhysicalType::BYTE_ARRAY, string.clone(), ConvertedType::UTF8, Some(1), 0),
        ("address.city", PhysicalType::BYTE_ARRAY, string.clone(), ConvertedType::UTF8, Some(2), 0),
        ("tags.list.item", PhysicalType::BYTE_ARRAY, string, ConvertedType::UTF8, Some(3), 1),
        (
            "_doc",
            PhysicalType::BYTE_ARRAY,
            Some(LogicalType::Bson),
            ConvertedType::BSON,
            Some(0),
            0,
        ),
        ("_key", PhysicalType::BYTE_ARRAY, None, ConvertedType::NONE, Some(0), 0),
    ] {
        let column = descr.column(leaf(&metadata, path));
        assert_eq!(column.physical_type(), physical, "{path}");
        assert_eq!(column.logical_type_ref(), logical.as_ref(), "{path}");
        assert_eq!(column.converted_type(), converted, "{path}");
        if let Some(def) = def {
            assert_eq!(column.max_def_level(), def, "{path}");
        }
        assert_eq!(column.max_rep_level(), rep, "{path}");
        let chunk = metadata.row_group(0).column(leaf(&metadata, path));
        assert!(matches!(chunk.compression(), Compression::ZSTD(_)), "{path}");
        let stats = chunk.statistics().unwrap_or_else(|| panic!("{path} has statistics"));
        assert!(stats.null_count_opt().is_some(), "{path} counts its nulls");
        assert!(chunk.column_index_offset().is_some(), "{path} has its column index");
        assert!(chunk.offset_index_offset().is_some(), "{path} has its offset index");
    }
    assert_eq!(descr.column(leaf(&metadata, "_id")).type_length(), 12);
    let tags = descr.root_schema().get_fields().iter().find(|f| f.name() == "tags").unwrap();
    assert_eq!(tags.get_basic_info().logical_type_ref(), Some(&LogicalType::List));
    // The Bloom filters of the contract: `_id`, `_key` and the rule's field.
    for path in ["_id", "_key", "createdAt"] {
        let chunk = metadata.row_group(0).column(leaf(&metadata, path));
        assert!(chunk.bloom_filter_offset().is_some(), "{path} has its Bloom filter");
    }
    // A document's statistics are cut to 64 bytes and say they are not exact.
    let doc = metadata.row_group(0).column(leaf(&metadata, "_doc")).statistics().unwrap();
    assert!(doc.min_bytes_opt().is_some_and(|m| m.len() <= 64));
    assert!(!doc.max_is_exact());
}

#[test]
fn the_documents_column_is_annotated_bson_and_read_back_as_its_bytes() {
    let rows = support::rows(0..10);
    let docs: Vec<Vec<u8>> = rows.iter().map(|r| r.doc.clone()).collect();
    let written =
        write_file(&support::table(true), &support::header(), rows, FileLayout::default()).unwrap();

    // Raw footer: BSON in the logical type and in the old converted type.
    let metadata = footer(&written.bytes);
    let doc = metadata.file_metadata().schema_descr().column(column(&metadata, "_doc"));
    assert_eq!(doc.logical_type_ref(), Some(&LogicalType::Bson));
    assert_eq!(doc.converted_type(), ConvertedType::BSON);
    // The node reads it as binary, with the stored schema and without it (as a reader of the format alone).
    for skip in [false, true] {
        let options = ArrowReaderOptions::new().with_skip_arrow_metadata(skip);
        let builder = ParquetRecordBatchReaderBuilder::try_new_with_options(
            Bytes::from(written.bytes.clone()),
            options,
        )
        .unwrap();
        let field = builder.schema().field_with_name("_doc").unwrap().clone();
        assert_eq!(field.data_type(), &DataType::Binary, "skip {skip}");
        let mut read = Vec::new();
        for batch in builder.build().unwrap() {
            let batch = batch.unwrap();
            let column = batch.column_by_name("_doc").unwrap();
            let values = column.as_any().downcast_ref::<BinaryArray>().unwrap();
            read.extend(values.iter().map(|v| v.unwrap().to_vec()));
        }
        let mut expected = docs.clone();
        expected.sort();
        read.sort();
        assert_eq!(read, expected, "skip {skip}");
    }
    // The archive's own reads take the documents as before.
    let rows = key_rows(&written.bytes, Expected { rows: 10, checksum: written.checksum }).unwrap();
    assert_eq!(rows.len(), 10);
}
