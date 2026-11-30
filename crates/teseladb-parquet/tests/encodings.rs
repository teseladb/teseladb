//! The encodings of the format, written by the node and read back (025 T136, FR-013, FR-062): plain,
//! dictionary, run length and bit packing, delta and byte stream split, in pages of both versions.

use std::rc::Rc;

use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::basic::{Compression, Encoding, ZstdLevel};
use teseladb_parquet::format::column::reader::get_typed_column_reader;
use teseladb_parquet::format::data_type::{
    BoolType, ByteArray, ByteArrayType, DataType, DoubleType, FloatType, Int32Type, Int64Type,
};
use teseladb_parquet::format::file::properties::{WriterProperties, WriterVersion};
use teseladb_parquet::format::file::reader::{FileReader, SerializedFileReader};
use teseladb_parquet::format::file::writer::SerializedFileWriter;
use teseladb_parquet::format::schema::parser::parse_message_type;

/// Writes `values` (every fifth one null) as the one column of a file and reads it back; returns the values
/// read and the encodings the column chunk names.
fn round_trip<T: DataType>(
    physical: &str,
    values: &[T::T],
    encoding: Option<Encoding>,
    version: WriterVersion,
) -> (Vec<T::T>, Vec<Encoding>)
where
    T::T: Clone,
{
    let schema =
        Rc::new(parse_message_type(&format!("message m {{ OPTIONAL {physical} v; }}")).unwrap());
    let mut builder = WriterProperties::builder()
        .set_writer_version(version)
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_data_page_row_count_limit(64)
        .set_write_batch_size(32);
    builder = match encoding {
        Some(encoding) => builder.set_dictionary_enabled(false).set_encoding(encoding),
        None => builder.set_dictionary_enabled(true),
    };
    let rows = values.len() + values.len() / 4;
    let defs: Vec<i16> = (0..rows).map(|i| i16::from(i % 5 != 4)).collect();

    let mut out = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut out, schema, Rc::new(builder.build())).unwrap();
    let mut row_group = writer.next_row_group().unwrap();
    let mut column = row_group.next_column().unwrap().unwrap();
    let present = defs.iter().filter(|d| **d == 1).count();
    column.typed::<T>().write_batch(&values[..present], Some(&defs), None).unwrap();
    column.close().unwrap();
    row_group.close().unwrap();
    writer.close().unwrap();

    let reader = SerializedFileReader::new(Bytes::from(out)).unwrap();
    let encodings: Vec<Encoding> = reader.metadata().row_group(0).column(0).encodings().collect();
    let row_group = reader.get_row_group(0).unwrap();
    let mut read = Vec::new();
    let mut read_defs = Vec::new();
    let (records, _, _) = get_typed_column_reader::<T>(row_group.get_column_reader(0).unwrap())
        .read_records(rows, Some(&mut read_defs), None, &mut read)
        .unwrap();
    assert_eq!(records, rows);
    assert_eq!(read_defs, defs);
    (read, encodings)
}

fn check<T: DataType>(physical: &str, values: Vec<T::T>, encoding: Option<Encoding>)
where
    T::T: Clone + PartialEq + std::fmt::Debug,
{
    for version in [WriterVersion::PARQUET_1_0, WriterVersion::PARQUET_2_0] {
        let (read, encodings) = round_trip::<T>(physical, &values, encoding, version);
        let present = read.len();
        assert_eq!(read, values[..present], "{physical} {encoding:?} {version:?}");
        match encoding {
            Some(encoding) => {
                assert!(encodings.contains(&encoding), "{encodings:?} without {encoding:?}")
            }
            None => assert!(
                encodings.contains(&Encoding::RLE_DICTIONARY)
                    || encodings.contains(&Encoding::PLAIN_DICTIONARY),
                "{encodings:?} without a dictionary"
            ),
        }
    }
}

fn ints(n: i64) -> Vec<i64> {
    (0..n).map(|i| (i * 7919) % 1000 - 500 + if i % 97 == 0 { i64::MAX / 3 } else { 0 }).collect()
}

fn names(n: usize) -> Vec<ByteArray> {
    (0..n).map(|i| ByteArray::from(format!("prefix-{:05}-{}", i / 3, i % 11).as_str())).collect()
}

#[test]
fn plain_values_read_back_as_written() {
    check::<Int32Type>(
        "INT32",
        ints(1000).iter().map(|v| *v as i32).collect(),
        Some(Encoding::PLAIN),
    );
    check::<Int64Type>("INT64", ints(1000), Some(Encoding::PLAIN));
    check::<DoubleType>(
        "DOUBLE",
        ints(1000).iter().map(|v| *v as f64 / 3.0).collect(),
        Some(Encoding::PLAIN),
    );
    check::<ByteArrayType>("BYTE_ARRAY", names(1000), Some(Encoding::PLAIN));
    check::<BoolType>("BOOLEAN", (0..1000).map(|i| i % 3 == 0).collect(), Some(Encoding::PLAIN));
}

#[test]
fn dictionary_values_read_back_as_written() {
    check::<Int64Type>("INT64", (0..1000).map(|i| i % 17).collect(), None);
    check::<ByteArrayType>(
        "BYTE_ARRAY",
        (0..1000).map(|i| ByteArray::from(format!("k{}", i % 13).as_str())).collect(),
        None,
    );
}

#[test]
fn run_length_booleans_read_back_as_written() {
    // Booleans are run length encoded in pages of the second version.
    let values: Vec<bool> = (0..1000).map(|i| (i / 40) % 2 == 0).collect();
    let (read, _) =
        round_trip::<BoolType>("BOOLEAN", &values, Some(Encoding::RLE), WriterVersion::PARQUET_2_0);
    assert_eq!(read, values[..read.len()]);
}

#[test]
fn delta_values_read_back_as_written() {
    check::<Int32Type>(
        "INT32",
        ints(1000).iter().map(|v| *v as i32).collect(),
        Some(Encoding::DELTA_BINARY_PACKED),
    );
    check::<Int64Type>("INT64", ints(1000), Some(Encoding::DELTA_BINARY_PACKED));
    check::<ByteArrayType>("BYTE_ARRAY", names(1000), Some(Encoding::DELTA_LENGTH_BYTE_ARRAY));
    check::<ByteArrayType>("BYTE_ARRAY", names(1000), Some(Encoding::DELTA_BYTE_ARRAY));
}

#[test]
fn byte_stream_split_values_read_back_as_written() {
    check::<FloatType>(
        "FLOAT",
        (0..1000).map(|i| i as f32 * 0.25).collect(),
        Some(Encoding::BYTE_STREAM_SPLIT),
    );
    check::<DoubleType>(
        "DOUBLE",
        (0..1000).map(|i| i as f64 / 7.0).collect(),
        Some(Encoding::BYTE_STREAM_SPLIT),
    );
    check::<Int64Type>("INT64", ints(1000), Some(Encoding::BYTE_STREAM_SPLIT));
}
