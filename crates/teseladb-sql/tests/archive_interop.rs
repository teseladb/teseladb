//! The archive's files as other readers of the format see them (025 FR-062, contracts/archive.md, «Objetos»): each
//! test writes a file with the archive's writer, reads it back with the node's reader and checks the raw fields of its
//! footer that a reader of another product relies on.

mod archive_support;

use archive_support as support;
use teseladb_bson::{Document, Value};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use teseladb_parquet::format::file::metadata::ParquetMetaData;
use teseladb_parquet::format::file::{MAX_VALUE_BYTES, SMALL_VALUES_PAGE_BYTES};
use teseladb_sql::archive::file::{
    ArchiveRow, Expected, FileLayout, check_file, key_rows, write_file,
};

/// The metadata of the file `bytes`, as the node's reader decodes its footer.
fn footer(bytes: &[u8]) -> std::rc::Rc<ParquetMetaData> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(bytes.to_vec())).unwrap();
    std::rc::Rc::clone(builder.metadata())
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
