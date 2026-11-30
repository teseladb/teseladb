//! The writer and the reader as state machines that ask for byte ranges (025 T138, FR-062): the writer hands
//! parts of the object to upload, the reader asks for the ranges it needs and reads only the columns asked;
//! every page's CRC is checked, a page declared over the page bound is refused before anything is reserved for it,
//! a page of one value of the largest size a document may have is written and read back, and
//! pages compressed with the codecs the node reads come back as written.

mod support;

use std::ops::Range;
use std::rc::Rc;

use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::basic::{Compression, GzipLevel, ZstdLevel};
use teseladb_parquet::format::data_type::{ByteArray, ByteArrayType, Int32Type, Int64Type};
use teseladb_parquet::format::file::properties::WriterProperties;
use teseladb_parquet::format::file::{MAX_PAGE_BYTES, MAX_VALUE_BYTES, SMALL_VALUES_PAGE_BYTES};
use teseladb_parquet::format::schema::parser::parse_message_type;
use teseladb_parquet::reader::{Reader, Step};
use teseladb_parquet::writer::Writer;

use support::{GROUPS, ROWS_PER_GROUP, test_file};

/// Drives a reader step against `file`, counting the bytes it asked for.
fn serve<T>(
    reader: &mut Reader,
    file: &Bytes,
    served: &mut u64,
    mut step: impl FnMut(&mut Reader) -> teseladb_parquet::format::errors::Result<Step<T>>,
) -> teseladb_parquet::format::errors::Result<T> {
    loop {
        match step(reader)? {
            Step::Ready(value) => return Ok(value),
            Step::Need(ranges) => {
                assert!(!ranges.is_empty(), "a step that needs nothing");
                let data: Vec<Bytes> = ranges
                    .iter()
                    .map(|r: &Range<u64>| {
                        assert!(r.end <= file.len() as u64, "{r:?} past the end");
                        *served += r.end - r.start;
                        file.slice(r.start as usize..r.end as usize)
                    })
                    .collect();
                reader.push(ranges, data)?;
            }
        }
    }
}

fn read_keys(file: &Bytes) -> teseladb_parquet::format::errors::Result<(Vec<i64>, u64)> {
    let mut reader = Reader::new(file.len() as u64);
    let mut served = 0;
    let metadata = serve(&mut reader, file, &mut served, |r| r.metadata())?;
    let mut keys = Vec::new();
    for group in 0..metadata.num_row_groups() {
        let columns = serve(&mut reader, file, &mut served, |r| r.columns(group, &[0]))?;
        let mut values = Vec::new();
        columns.read::<Int64Type>(0, &mut values, None)?;
        keys.extend(values);
    }
    Ok((keys, served))
}

#[test]
fn the_reader_asks_only_for_the_footer_and_the_columns_it_reads() {
    let file = test_file();
    let (keys, served) = read_keys(&file).unwrap();
    assert_eq!(keys, (0..GROUPS * ROWS_PER_GROUP).collect::<Vec<_>>());
    // One column of three, and the footer: well under the whole file.
    assert!(served < file.len() as u64 * 2 / 3, "served {served} of {}", file.len());
}

#[test]
fn the_reader_reads_the_optional_columns_with_their_levels() {
    let file = test_file();
    let mut reader = Reader::new(file.len() as u64);
    let mut served = 0;
    serve(&mut reader, &file, &mut served, |r| r.metadata()).unwrap();
    let columns = serve(&mut reader, &file, &mut served, |r| r.columns(1, &[1])).unwrap();
    let mut names = Vec::new();
    let mut defs = Vec::new();
    columns.read::<ByteArrayType>(1, &mut names, Some(&mut defs)).unwrap();
    assert_eq!(defs.len(), ROWS_PER_GROUP as usize);
    let expected: Vec<ByteArray> = (ROWS_PER_GROUP..2 * ROWS_PER_GROUP)
        .filter_map(support::name_of)
        .map(|n| ByteArray::from(n.as_str()))
        .collect();
    assert_eq!(names, expected);
}

#[test]
fn a_column_not_asked_for_is_refused() {
    let file = test_file();
    let mut reader = Reader::new(file.len() as u64);
    let mut served = 0;
    serve(&mut reader, &file, &mut served, |r| r.metadata()).unwrap();
    let columns = serve(&mut reader, &file, &mut served, |r| r.columns(0, &[0])).unwrap();
    let mut values = Vec::new();
    assert!(columns.read::<ByteArrayType>(1, &mut values, None).is_err());
}

#[test]
fn a_damaged_page_is_refused_by_its_crc() {
    let file = test_file();
    let metadata = {
        let mut reader = Reader::new(file.len() as u64);
        let mut served = 0;
        serve(&mut reader, &file, &mut served, |r| r.metadata()).unwrap()
    };
    let chunk = metadata.row_group(0).column(0);
    let (start, length) = chunk.byte_range();
    // A byte in the middle of the chunk's last page: inside page data, not a header.
    let mut damaged = file.to_vec();
    let at = (start + length - 3) as usize;
    damaged[at] ^= 0x40;
    let err = read_keys(&Bytes::from(damaged)).unwrap_err().to_string();
    assert!(err.contains("CRC"), "{err}");
}

/// 025 FR-062, contracts/archive.md: the footer and the page index carry no checksum. A file
/// whose metadata names ranges past its end (here: only the footer of a file, its offsets those
/// of the whole one) is refused by the reader, never handed to the store as ranges to read.
#[test]
fn a_footer_that_names_ranges_past_the_end_of_its_file_is_refused() {
    let file = test_file();
    let len = file.len();
    let metadata_len = u32::from_le_bytes(file[len - 8..len - 4].try_into().unwrap()) as usize;
    let tail = file.slice(len - 8 - metadata_len..len);
    let mut reader = Reader::new(tail.len() as u64);
    let mut served = 0;
    // The page index, or else a chunk of the last row group, lies past the tail's length.
    let read = serve(&mut reader, &tail, &mut served, |r| r.metadata()).and_then(|metadata| {
        let group = metadata.num_row_groups() - 1;
        let columns = metadata.row_group(group).num_columns();
        (0..columns).try_for_each(|c| {
            serve(&mut reader, &tail, &mut served, |r| r.columns(group, &[c])).map(|_| ())
        })
    });
    let err = read.unwrap_err().to_string();
    assert!(err.contains("outside a file"), "{err}");
}

#[test]
fn a_page_declared_over_the_page_bound_is_refused_before_it_is_read() {
    // One page of a little over 1 MiB, so its declared size takes a 4-byte varint that can say up to 128 MiB.
    let schema = Rc::new(parse_message_type("message m { REQUIRED INT32 v; }").unwrap());
    let properties = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .set_dictionary_enabled(false)
        .set_data_page_size_limit(4 << 20)
        .set_data_page_row_count_limit(1 << 20)
        .set_write_batch_size(1 << 20)
        .build();
    let values: Vec<i32> = (0..300_000).collect();
    let mut writer = Writer::new(schema, Rc::new(properties), 1 << 20).unwrap();
    {
        let mut row_group = writer.next_row_group().unwrap();
        let mut column = row_group.next_column().unwrap().unwrap();
        column.typed::<Int32Type>().write_batch(&values, None, None).unwrap();
        column.close().unwrap();
        row_group.close().unwrap();
    }
    let (parts, metadata) = writer.finish().unwrap();
    let mut file: Vec<u8> = parts.iter().flat_map(|p| p.to_vec()).collect();
    let header = metadata.row_group(0).column(0).data_page_offset() as usize;
    // Field 1 (type, i32) = DATA_PAGE, then field 2 (uncompressed size, i32) as a zigzag varint.
    assert_eq!(&file[header..header + 3], &[0x15, 0x00, 0x15]);
    let declared = u32::try_from(MAX_PAGE_BYTES + 1).unwrap();
    assert!(declared < 1 << 27, "the bound must fit the 4-byte varint of this page");
    let mut zigzag = declared * 2;
    for byte in &mut file[header + 3..header + 7] {
        *byte = (zigzag & 0x7F) as u8 | 0x80;
        zigzag >>= 7;
    }
    file[header + 6] &= 0x7F;
    let file = Bytes::from(file);
    let mut reader = Reader::new(file.len() as u64);
    let mut served = 0;
    serve(&mut reader, &file, &mut served, |r| r.metadata()).unwrap();
    let columns = serve(&mut reader, &file, &mut served, |r| r.columns(0, &[0])).unwrap();
    let mut read = Vec::new();
    let err = columns.read::<Int32Type>(0, &mut read, None).unwrap_err().to_string();
    assert!(err.contains(&format!("more than the {MAX_PAGE_BYTES}")), "{err}");
}

#[test]
fn values_of_the_largest_size_a_document_may_have_are_written_whole_and_read_back() {
    // A value cannot be cut across pages: a page holds the values that pass its budget whole. With nulls between
    // them the writer cuts by levels and may put two in one page.
    let schema = Rc::new(parse_message_type("message m { OPTIONAL BYTE_ARRAY v; }").unwrap());
    // Without a dictionary the values go to the data pages, which the offset index lists.
    let properties = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .set_dictionary_enabled(false)
        .build();
    let big = |fill: u8| ByteArray::from(vec![fill; MAX_VALUE_BYTES]);
    let values = vec![ByteArray::from("small"), big(b'a'), big(b'b'), ByteArray::from("tail")];
    let levels = [1i16, 1, 0, 1, 1];
    let mut writer = Writer::new(schema, Rc::new(properties), 1 << 20).unwrap();
    {
        let mut row_group = writer.next_row_group().unwrap();
        let mut column = row_group.next_column().unwrap().unwrap();
        column.typed::<ByteArrayType>().write_batch(&values, Some(&levels), None).unwrap();
        column.close().unwrap();
        row_group.close().unwrap();
    }
    let (parts, _) = writer.finish().unwrap();
    let file = Bytes::from(parts.iter().flat_map(|p| p.to_vec()).collect::<Vec<u8>>());
    let mut reader = Reader::new(file.len() as u64);
    let mut served = 0;
    let metadata = serve(&mut reader, &file, &mut served, |r| r.metadata()).unwrap();
    // Uncompressed, so the offset index gives each page's whole size: one passes the small values' 8 MiB.
    let pages = metadata.page_index_for_row_group(0);
    let pages = pages.page_locations(0).expect("the file has its offset index");
    let largest = pages.iter().map(|p| p.compressed_page_size).max().unwrap();
    let largest = usize::try_from(largest).unwrap();
    assert!(
        largest > SMALL_VALUES_PAGE_BYTES && largest <= MAX_PAGE_BYTES,
        "largest page {largest}"
    );
    let columns = serve(&mut reader, &file, &mut served, |r| r.columns(0, &[0])).unwrap();
    let (mut read, mut defs) = (Vec::new(), Vec::new());
    columns.read::<ByteArrayType>(0, &mut read, Some(&mut defs)).unwrap();
    assert_eq!(defs, levels);
    assert_eq!(read, values);
}

#[test]
fn the_writer_hands_parts_of_at_least_the_part_size_until_the_last() {
    let schema = Rc::new(parse_message_type(support::SCHEMA).unwrap());
    let part = 64 << 10;
    let mut writer = Writer::new(schema, support::properties(), part).unwrap();
    let mut handed = Vec::new();
    for group in 0..20i64 {
        {
            let mut row_group = writer.next_row_group().unwrap();
            let keys: Vec<i64> = (group * 5000..(group + 1) * 5000).collect();
            let mut column = row_group.next_column().unwrap().unwrap();
            column.typed::<Int64Type>().write_batch(&keys, None, None).unwrap();
            column.close().unwrap();
            // No name and no score in these rows.
            let nulls = vec![0i16; 5000];
            let mut column = row_group.next_column().unwrap().unwrap();
            column.typed::<ByteArrayType>().write_batch(&[], Some(&nulls), None).unwrap();
            column.close().unwrap();
            let mut column = row_group.next_column().unwrap().unwrap();
            column
                .typed::<teseladb_parquet::format::data_type::DoubleType>()
                .write_batch(&[], Some(&nulls), None)
                .unwrap();
            column.close().unwrap();
            row_group.close().unwrap();
        }
        handed.extend(writer.take_parts());
    }
    let (last, _) = writer.finish().unwrap();
    assert!(handed.len() > 1, "{} parts before the end", handed.len());
    assert!(handed.iter().all(|p| p.len() >= part), "a part under {part} bytes");
    handed.extend(last);
    let file = Bytes::from(handed.iter().flat_map(|p| p.to_vec()).collect::<Vec<u8>>());
    let (keys, _) = read_keys(&file).unwrap();
    assert_eq!(keys, (0..100_000).collect::<Vec<i64>>());
}

#[test]
fn pages_of_every_codec_the_node_reads_come_back_as_written() {
    let values: Vec<i64> = (0..5000).map(|i| i * 3 % 1000).collect();
    for codec in [
        Compression::UNCOMPRESSED,
        Compression::ZSTD(ZstdLevel::default()),
        Compression::SNAPPY,
        Compression::GZIP(GzipLevel::default()),
        Compression::LZ4,
        Compression::LZ4_RAW,
    ] {
        let schema = Rc::new(parse_message_type("message m { REQUIRED INT64 v; }").unwrap());
        let properties = WriterProperties::builder().set_compression(codec).build();
        let mut writer = Writer::new(schema, Rc::new(properties), 1 << 20).unwrap();
        {
            let mut row_group = writer.next_row_group().unwrap();
            let mut column = row_group.next_column().unwrap().unwrap();
            column.typed::<Int64Type>().write_batch(&values, None, None).unwrap();
            column.close().unwrap();
            row_group.close().unwrap();
        }
        let (parts, metadata) = writer.finish().unwrap();
        assert_eq!(metadata.row_group(0).column(0).compression(), codec);
        let file = Bytes::from(parts.iter().flat_map(|p| p.to_vec()).collect::<Vec<u8>>());
        let (keys, _) = read_keys(&file).unwrap();
        assert_eq!(keys, values, "{codec}");
    }
}
