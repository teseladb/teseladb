//! The archive's files as other readers of the format see them (025 FR-062, contracts/archive.md, «Objetos»): each
//! test writes a file with the archive's writer, reads it back with the node's reader and checks the raw fields of its
//! footer that a reader of another product relies on.

mod archive_support;

use std::rc::Rc;

use archive_support as support;
use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, TimeUnit};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use teseladb_parquet::format::basic::{ConvertedType, LogicalType, Type as PhysicalType};
use teseladb_parquet::format::file::metadata::ParquetMetaData;
use teseladb_parquet::format::file::{MAX_VALUE_BYTES, SMALL_VALUES_PAGE_BYTES};
use teseladb_sql::archive::file::{
    ArchiveRow, Expected, FileLayout, check_file, key_rows, write_file,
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
