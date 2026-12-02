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
