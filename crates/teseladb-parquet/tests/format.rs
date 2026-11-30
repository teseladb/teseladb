//! The metadata of a file, written with the node's own codec of the format's compact encoding, read as it was
//! written (025 T134, FR-062).

mod support;

use teseladb_parquet::format::basic::{Compression, Encoding, Type as PhysicalType};
use teseladb_parquet::format::file::metadata::{
    PageIndexPolicy, ParquetMetaData, ParquetMetaDataReader, ParquetMetaDataWriter,
};
use teseladb_parquet::format::file::statistics::Statistics;

use support::{GROUPS, ROWS_PER_GROUP, test_file};

fn read_metadata(bytes: &teseladb_parquet::bytes::Bytes) -> ParquetMetaData {
    ParquetMetaDataReader::new()
        .with_page_index_policy(PageIndexPolicy::Required)
        .parse_and_finish(bytes)
        .unwrap()
}

#[test]
fn the_footer_names_the_schema_the_row_groups_and_the_codec() {
    let bytes = test_file();
    let metadata = read_metadata(&bytes);

    let file = metadata.file_metadata();
    assert_eq!(file.num_rows(), GROUPS * ROWS_PER_GROUP);
    let schema = file.schema_descr();
    assert_eq!(schema.num_columns(), 3);
    assert_eq!(schema.column(0).name(), "key");
    assert_eq!(schema.column(0).physical_type(), PhysicalType::INT64);
    assert_eq!(schema.column(1).physical_type(), PhysicalType::BYTE_ARRAY);
    assert_eq!(schema.column(2).max_def_level(), 1);

    assert_eq!(metadata.num_row_groups(), GROUPS as usize);
    for group in metadata.row_groups() {
        assert_eq!(group.num_rows(), ROWS_PER_GROUP);
        for column in group.columns() {
            assert!(matches!(column.compression(), Compression::ZSTD(_)));
            assert!(column.compressed_size() > 0);
            assert!(column.bloom_filter_offset().is_some(), "a Bloom filter per column chunk");
        }
    }
}

#[test]
fn the_statistics_of_each_row_group_bound_its_values() {
    let bytes = test_file();
    let metadata = read_metadata(&bytes);
    for (index, group) in metadata.row_groups().iter().enumerate() {
        let first = index as i64 * ROWS_PER_GROUP;
        match group.column(0).statistics() {
            Some(Statistics::Int64(stats)) => {
                assert_eq!(stats.min_opt(), Some(&first));
                assert_eq!(stats.max_opt(), Some(&(first + ROWS_PER_GROUP - 1)));
                assert_eq!(stats.null_count_opt(), Some(0));
            }
            other => panic!("statistics of the key: {other:?}"),
        }
        let nulls = (first..first + ROWS_PER_GROUP).filter(|k| k % 7 == 0).count() as u64;
        assert_eq!(group.column(1).statistics().unwrap().null_count_opt(), Some(nulls));
    }
}

#[test]
fn the_page_index_locates_every_page_and_bounds_it() {
    let bytes = test_file();
    let metadata = read_metadata(&bytes);
    for group in 0..GROUPS as usize {
        let index = metadata.page_index_for_row_group(group);
        let pages = index.offset_index(0).expect("an offset index").page_locations();
        // A page every 100 rows at most.
        assert!(pages.len() >= (ROWS_PER_GROUP / 100) as usize, "{} pages", pages.len());
        assert_eq!(pages[0].first_row_index, 0);
        assert!(
            pages
                .windows(2)
                .all(|w| w[0].offset + i64::from(w[0].compressed_page_size) <= w[1].offset)
        );
        let column_index = index.column_index(0).expect("a column index");
        assert_eq!(column_index.num_pages() as usize, pages.len());
    }
}

#[test]
fn metadata_written_by_the_node_reads_back_the_same() {
    let bytes = test_file();
    let metadata = read_metadata(&bytes);

    // The footer alone: the metadata, its length and the magic.
    let mut footer = Vec::new();
    ParquetMetaDataWriter::new(&mut footer, &metadata).finish().unwrap();
    let length = u32::from_le_bytes(footer[footer.len() - 8..footer.len() - 4].try_into().unwrap());
    assert_eq!(&footer[footer.len() - 4..], b"PAR1");
    let encoded = &footer[footer.len() - 8 - length as usize..footer.len() - 8];
    let decoded = ParquetMetaDataReader::decode_metadata(encoded).unwrap();

    assert_eq!(decoded.file_metadata().num_rows(), metadata.file_metadata().num_rows());
    assert_eq!(decoded.file_metadata().schema(), metadata.file_metadata().schema());
    assert_eq!(decoded.num_row_groups(), metadata.num_row_groups());
    for (left, right) in decoded.row_groups().iter().zip(metadata.row_groups()) {
        assert_eq!(left.num_rows(), right.num_rows());
        for (a, b) in left.columns().iter().zip(right.columns()) {
            assert_eq!(a.compression(), b.compression());
            assert_eq!(a.statistics(), b.statistics());
            assert_eq!(a.data_page_offset(), b.data_page_offset());
            assert_eq!(a.compressed_size(), b.compressed_size());
            assert_eq!(a.bloom_filter_offset(), b.bloom_filter_offset());
            assert!(a.encodings().any(|e| e == Encoding::PLAIN || e == Encoding::RLE_DICTIONARY));
        }
    }
}
