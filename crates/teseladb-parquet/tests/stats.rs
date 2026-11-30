//! The statistics of row groups, the page index and the Bloom filters (025 T137, FR-062, FR-067): what lets
//! a read of the archive skip row groups, pages and values.

mod support;

use teseladb_parquet::format::data_type::ByteArray;
use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
use teseladb_parquet::format::file::page_index::column_index::ColumnIndexMetaData;
use teseladb_parquet::format::file::properties::ReaderProperties;
use teseladb_parquet::format::file::reader::FileReader;
use teseladb_parquet::format::file::serialized_reader::{ReadOptionsBuilder, SerializedFileReader};
use teseladb_parquet::format::file::statistics::Statistics;

use support::{GROUPS, ROWS_PER_GROUP, name_of, test_file};

fn reader_with_bloom_filters() -> SerializedFileReader<teseladb_parquet::bytes::Bytes> {
    let options = ReadOptionsBuilder::new()
        .with_reader_properties(ReaderProperties::builder().set_read_bloom_filter(true).build())
        .build();
    SerializedFileReader::new_with_options(test_file(), options).unwrap()
}

#[test]
fn row_group_statistics_let_a_range_skip_the_groups_outside_it() {
    let bytes = test_file();
    let metadata = ParquetMetaDataReader::new().parse_and_finish(&bytes).unwrap();
    // Keys 1500..1600 live in the second row group only.
    let wanted = 1500..1600i64;
    let kept: Vec<usize> = metadata
        .row_groups()
        .iter()
        .enumerate()
        .filter(|(_, group)| match group.column(0).statistics() {
            Some(Statistics::Int64(s)) => {
                *s.max_opt().unwrap() >= wanted.start && *s.min_opt().unwrap() < wanted.end
            }
            _ => true,
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(kept, vec![1]);
}

#[test]
fn the_page_index_lets_a_range_skip_the_pages_outside_it() {
    let bytes = test_file();
    let metadata = ParquetMetaDataReader::new()
        .with_page_index_policy(PageIndexPolicy::Required)
        .parse_and_finish(&bytes)
        .unwrap();
    let index = metadata.page_index_for_row_group(0);
    let Some(ColumnIndexMetaData::INT64(column)) = index.column_index(0) else {
        panic!("an index of the key column");
    };
    let pages = index.offset_index(0).unwrap().page_locations();
    // Keys 250..260 are in one page of the first row group.
    let hit: Vec<usize> = (0..pages.len())
        .filter(|&p| {
            let min = column.min_value(p).unwrap();
            let max = column.max_value(p).unwrap();
            *max >= 250 && *min < 260
        })
        .collect();
    assert_eq!(hit.len(), 1, "pages {hit:?} of {}", pages.len());
    let page = hit[0];
    assert!(pages[page].first_row_index <= 250);
    assert!(page + 1 == pages.len() || pages[page + 1].first_row_index > 259);
}

#[test]
fn every_present_value_is_in_its_bloom_filter() {
    let reader = reader_with_bloom_filters();
    for group in 0..GROUPS as usize {
        let row_group = reader.get_row_group(group).unwrap();
        let keys = row_group.get_column_bloom_filter(0).expect("a filter of the key");
        let names = row_group.get_column_bloom_filter(1).expect("a filter of the name");
        for key in group as i64 * ROWS_PER_GROUP..(group as i64 + 1) * ROWS_PER_GROUP {
            assert!(keys.check(&key), "key {key} missing from its filter");
            if let Some(name) = name_of(key) {
                assert!(names.check(&ByteArray::from(name.as_str())), "{name} missing");
            }
        }
    }
}

#[test]
fn most_absent_values_are_not_in_the_bloom_filter() {
    let reader = reader_with_bloom_filters();
    let row_group = reader.get_row_group(0).unwrap();
    let keys = row_group.get_column_bloom_filter(0).unwrap();
    let probes = 10_000i64;
    let false_positives =
        (1_000_000..1_000_000 + probes).filter(|key| keys.check(key)).count() as i64;
    // The writer's default false positive probability is 5 %.
    assert!(false_positives < probes / 10, "{false_positives} false positives of {probes}");
}
