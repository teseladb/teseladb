//! The reader of record batches and its options (025 T043, T212), as the original answers them: builders and
//! readers describe themselves, metrics travel with the builder, the options carry their page index masks to a
//! metadata reader, and a column without a bloom filter has none.

mod support;

use teseladb_parquet::format::arrow::arrow_reader::metrics::ArrowReaderMetrics;
use teseladb_parquet::format::arrow::arrow_reader::{
    ArrowReaderOptions, ParquetRecordBatchReaderBuilder,
};
use teseladb_parquet::format::file::metadata::{
    ColumnChunkMask, PageIndexPolicy, ParquetMetaDataReader,
};

use support::test_file;

#[test]
fn builders_and_readers_describe_themselves_and_carry_their_metrics() {
    let builder = ParquetRecordBatchReaderBuilder::try_new(test_file()).expect("a builder");
    let described = format!("{builder:?}");
    assert!(described.starts_with("ArrowReaderBuilder<T>"), "{described}");
    assert!(described.contains("SyncReader"), "{described}");
    let metrics = ArrowReaderMetrics::enabled();
    let reader = builder.with_metrics(metrics).build().expect("a reader");
    assert!(format!("{reader:?}").starts_with("ParquetRecordBatchReader"));
    assert_eq!(reader.map(|batch| batch.expect("a batch").num_rows()).sum::<usize>(), 3_000);
}

#[test]
fn reader_options_give_a_metadata_reader_their_index_masks() {
    let bytes = test_file();
    let options = ArrowReaderOptions::new()
        .with_page_index_policy(PageIndexPolicy::Required)
        .with_page_index_mask(ColumnChunkMask::columns([0]));
    assert_eq!(options.column_index_mask(), &ColumnChunkMask::columns([0]));
    assert_eq!(options.offset_index_mask(), &ColumnChunkMask::columns([0]));
    let metadata = ParquetMetaDataReader::new()
        .with_arrow_reader_options(Some(&options))
        .parse_and_finish(&bytes)
        .expect("metadata with its page index");
    assert!(metadata.page_index().is_some());
    // Only the offset index asked for: its policy alone makes the reader read indexes.
    let offsets_only =
        ArrowReaderOptions::new().with_offset_index_policy(PageIndexPolicy::Required);
    let metadata = ParquetMetaDataReader::new()
        .with_arrow_reader_options(Some(&offsets_only))
        .parse_and_finish(&bytes)
        .expect("metadata with offsets");
    assert!(metadata.page_index().is_some());
    // No options leave the reader as it was.
    let plain = ParquetMetaDataReader::new().with_arrow_reader_options(None);
    assert!(plain.parse_and_finish(&bytes).expect("metadata").page_index().is_none());
}

#[test]
fn a_column_written_without_a_bloom_filter_has_none() {
    let bytes = support::open_file(support::get_test_path("alltypes_plain.parquet"));
    let builder = ParquetRecordBatchReaderBuilder::try_new(bytes).expect("a builder");
    assert!(builder.get_row_group_column_bloom_filter(0, 0).expect("no error").is_none());
}
