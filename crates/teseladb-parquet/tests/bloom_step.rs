//! The Bloom filter step of the reader (025 FR-062, FR-067): it asks only for the byte range of a column chunk's
//! filter and answers whether a value may be in the row group, so a scan for a value skips the groups whose
//! filter says it is not there without reading their pages.

mod support;

use std::ops::Range;

use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::data_type::ByteArray;
use teseladb_parquet::format::errors::Result;
use teseladb_parquet::format::file::properties::WriterProperties;
use teseladb_parquet::format::file::writer::SerializedFileWriter;
use teseladb_parquet::format::schema::parser::parse_message_type;
use teseladb_parquet::reader::{Reader, Step};

use support::{GROUPS, ROWS_PER_GROUP, name_of, test_file};

/// Drives a reader step against `file`, keeping the ranges it asked for.
fn serve<T>(
    reader: &mut Reader,
    file: &Bytes,
    asked: &mut Vec<Range<u64>>,
    mut step: impl FnMut(&mut Reader) -> Result<Step<T>>,
) -> Result<T> {
    loop {
        match step(reader)? {
            Step::Ready(value) => return Ok(value),
            Step::Need(ranges) => {
                assert!(!ranges.is_empty(), "a step that needs nothing");
                let data =
                    ranges.iter().map(|r| file.slice(r.start as usize..r.end as usize)).collect();
                asked.extend(ranges.iter().cloned());
                reader.push(ranges, data)?;
            }
        }
    }
}

/// A reader of `file` whose metadata is read.
fn opened(file: &Bytes) -> Reader {
    let mut reader = Reader::new(file.len() as u64);
    serve(&mut reader, file, &mut Vec::new(), |r| r.metadata()).unwrap();
    reader
}

#[test]
fn the_filter_step_asks_only_for_the_filter_of_the_column_chunk() {
    let file = test_file();
    let mut reader = opened(&file);
    let metadata = serve(&mut reader, &file, &mut Vec::new(), |r| r.metadata()).unwrap();
    let chunk = metadata.row_group(1).column(0);
    let offset = chunk.bloom_filter_offset().unwrap() as u64;
    let length = chunk.bloom_filter_length().unwrap() as u64;

    let mut asked = Vec::new();
    let key = ROWS_PER_GROUP + 5;
    let found = serve(&mut reader, &file, &mut asked, |r| r.may_contain(1, 0, &key)).unwrap();

    assert!(found);
    assert_eq!(asked, vec![offset..offset + length]);
    // The filter is kept: a second value of the same chunk asks for nothing.
    let mut again = Vec::new();
    serve(&mut reader, &file, &mut again, |r| r.may_contain(1, 0, &(key + 1))).unwrap();
    assert!(again.is_empty());
}

#[test]
fn every_value_of_a_row_group_may_be_in_it_and_most_absent_values_are_not() {
    let file = test_file();
    let mut reader = opened(&file);
    for group in 0..GROUPS as usize {
        let keys = group as i64 * ROWS_PER_GROUP..(group as i64 + 1) * ROWS_PER_GROUP;
        for key in keys {
            let found =
                serve(&mut reader, &file, &mut Vec::new(), |r| r.may_contain(group, 0, &key));
            assert!(found.unwrap(), "key {key} of group {group}");
        }
    }
    let absent = (0..10_000i64).map(|k| GROUPS * ROWS_PER_GROUP + 1_000_000 + k);
    let false_positives = absent
        .filter(|key| {
            serve(&mut reader, &file, &mut Vec::new(), |r| r.may_contain(0, 0, key)).unwrap()
        })
        .count();
    assert!(false_positives < 1_000, "{false_positives} of 10,000 absent keys found");
}

#[test]
fn a_text_value_is_checked_by_its_bytes() {
    let file = test_file();
    let mut reader = opened(&file);
    let name = name_of(1).unwrap();
    let present = ByteArray::from(name.as_str());
    let found = serve(&mut reader, &file, &mut Vec::new(), |r| r.may_contain(0, 1, &present));
    assert!(found.unwrap());
}

#[test]
fn a_column_without_a_filter_may_hold_any_value_and_asks_for_nothing() {
    let schema = parse_message_type("message m { REQUIRED INT64 key; }").unwrap();
    let props = WriterProperties::builder().set_bloom_filter_enabled(false).build();
    let mut out = Vec::new();
    let mut writer =
        SerializedFileWriter::new(&mut out, std::rc::Rc::new(schema), std::rc::Rc::new(props))
            .unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<teseladb_parquet::format::data_type::Int64Type>()
        .write_batch(&[1, 2, 3], None, None)
        .unwrap();
    column.close().unwrap();
    group.close().unwrap();
    writer.close().unwrap();
    let file = Bytes::from(out);

    let mut reader = opened(&file);
    let mut asked = Vec::new();
    let found = serve(&mut reader, &file, &mut asked, |r| r.may_contain(0, 0, &42i64)).unwrap();
    assert!(found);
    assert!(asked.is_empty());
}

#[test]
fn a_damaged_filter_is_refused() {
    let file = test_file();
    let mut reader = opened(&file);
    let metadata = serve(&mut reader, &file, &mut Vec::new(), |r| r.metadata()).unwrap();
    let offset = metadata.row_group(0).column(0).bloom_filter_offset().unwrap() as usize;
    let mut bytes = file.to_vec();
    // The first byte of the filter's header: its first field is no longer the bitset's length.
    bytes[offset] = 0xFF;
    let damaged = Bytes::from(bytes);

    let result = serve(&mut reader, &damaged, &mut Vec::new(), |r| r.may_contain(0, 0, &1i64));
    assert!(result.is_err());
}

#[test]
fn the_filter_step_needs_the_metadata_and_a_column_of_the_file() {
    let file = test_file();
    let mut fresh = Reader::new(file.len() as u64);
    assert!(fresh.may_contain(0, 0, &1i64).is_err());

    let mut reader = opened(&file);
    assert!(reader.may_contain(GROUPS as usize, 0, &1i64).is_err());
    assert!(reader.may_contain(0, 3, &1i64).is_err());
}
