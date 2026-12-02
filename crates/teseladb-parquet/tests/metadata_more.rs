//! The metadata of a file read back and rebuilt (025 T043, T212): a builder of metadata shows the row groups and
//! page index it holds, rebuilds metadata equal to the original, and metadata without its page index or with fewer
//! row groups is not equal to it — as the original's metadata compares.

mod support;

use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};

use support::{GROUPS, test_file};

#[test]
fn metadata_rebuilt_from_its_builder_is_equal_and_without_its_parts_is_not() {
    let bytes = test_file();
    let with_index = ParquetMetaDataReader::new()
        .with_page_index_policy(PageIndexPolicy::Required)
        .parse_and_finish(&bytes)
        .expect("metadata with its page index");
    let without_index = ParquetMetaDataReader::new().parse_and_finish(&bytes).expect("metadata");
    assert!(with_index != without_index, "the page index makes them differ");
    assert!(with_index == with_index.clone());

    let builder = with_index.clone().into_builder();
    assert_eq!(builder.row_groups().len(), usize::try_from(GROUPS).expect("few groups"));
    assert!(builder.page_index().is_some());
    assert!(builder.build() == with_index);

    let mut fewer = without_index.clone().into_builder();
    let mut groups = fewer.take_row_groups();
    groups.pop();
    let fewer = fewer.set_row_groups(groups).build();
    assert!(fewer != without_index);

    let schema = with_index.file_metadata().schema_descr_ptr();
    assert_eq!(schema.num_columns(), with_index.file_metadata().schema_descr().num_columns());
    let column = with_index.row_group(0).column(0);
    assert_eq!(column.index_page_offset(), None);
    assert!(with_index.memory_size() > without_index.memory_size());
}

#[test]
fn a_reader_knows_the_size_of_the_footer_it_read_and_needs_metadata_for_page_indexes() {
    let bytes = test_file();
    let mut reader = ParquetMetaDataReader::new();
    assert_eq!(reader.metadata_size(), None);
    reader.try_parse(&bytes).expect("metadata");
    let size = reader.metadata_size().expect("a footer read");
    assert!(size > 8 && size < bytes.len(), "{size}");
    // Without metadata there are no page indexes to read.
    let error = ParquetMetaDataReader::new().read_page_index_and_finish(&bytes).unwrap_err();
    assert!(error.to_string().contains("without ParquetMetaData"), "{error}");
}

#[test]
fn only_byte_array_columns_have_their_dictionary_read() {
    let bytes = test_file();
    let metadata = ParquetMetaDataReader::new().parse_and_finish(&bytes).expect("metadata");
    // The key is an integer column.
    let read = ParquetMetaDataReader::read_column_dictionary(&bytes, &metadata, 0, 0);
    assert!(read.expect("no error").is_none());
}

#[test]
fn a_mask_with_an_empty_axis_selects_nothing_and_indexes_past_its_bounds_are_out() {
    use teseladb_parquet::format::file::metadata::ColumnChunkMask;
    assert!(ColumnChunkMask::none().is_none());
    assert!(ColumnChunkMask::columns([]).is_none());
    assert!(ColumnChunkMask::row_groups([]).is_none());
    assert!(!ColumnChunkMask::all().is_none());
    assert!(!ColumnChunkMask::columns([1]).is_none());
    let huge = usize::try_from(u32::MAX).expect("a 64-bit target") + 1;
    assert!(!ColumnChunkMask::all().includes_row_group(huge, usize::MAX));
}
