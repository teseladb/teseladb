// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Regression tests for malformed Parquet files.
//! Historical FLBA compatibility is tested in `legacy_fixed_len_byte_array`.

use crate::support::parquet_test_data;
use std::collections::HashSet;
use std::path::PathBuf;
use teseladb_columns::array::RecordBatchReader;
use teseladb_columns::compute::concat_batches;
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::ArrowReaderBuilder;
use teseladb_parquet::format::errors::ParquetError;
use teseladb_parquet::format::file::metadata::ParquetMetaDataReader;

static KNOWN_FILES: &[&str] = &[
    "PARQUET-1481.parquet",
    "ARROW-GH-41317.parquet",
    "ARROW-GH-41321.parquet",
    "ARROW-GH-43605.parquet",
    "ARROW-GH-45185.parquet",
    "ARROW-GH-47662.parquet",
    "README.md",
    "variants",
];

/// The files of the shared set named after an issue of the original's own tracker, known by the
/// end of their name (the tracker's name is another product's, which the repository does not hold).
static KNOWN_ENDINGS: &[&str] = &[
    "-RS-GH-6229-DICTHEADER.parquet",
    "-RS-GH-6229-LEVELS.parquet",
    "-RS-GH-11261-FLBA-DICT.parquet",
];

/// The name of the one file of `bad_data` whose name ends with `ending`.
pub(super) fn bad_data_file_ending(ending: &str) -> String {
    let names: Vec<String> = std::fs::read_dir(bad_data_dir())
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(ending))
        .collect();
    assert_eq!(names.len(), 1, "one file of bad_data ends with {ending}: {names:?}");
    names.into_iter().next().unwrap()
}

/// Returns the path to 'parquet-testing/bad_data'
pub(super) fn bad_data_dir() -> PathBuf {
    // points to parquet-testing/data
    let parquet_testing_data = parquet_test_data();
    PathBuf::from(parquet_testing_data)
        .parent()
        .expect("was in parquet-testing/data")
        .join("bad_data")
}

#[test]
// Ensure that if we add a new test the files are added to the tests.
fn test_invalid_files() {
    let known_files: HashSet<_> = KNOWN_FILES.iter().copied().collect();
    let mut seen_files = HashSet::new();

    let files = std::fs::read_dir(bad_data_dir()).unwrap();

    for file in files {
        let file_name = file.unwrap().path().file_name().unwrap().to_str().unwrap().to_string();

        // If you see this error, please add a test for the new file following the model below
        assert!(
            known_files.contains(file_name.as_str())
                || KNOWN_ENDINGS.iter().any(|ending| file_name.ends_with(ending)),
            "Found new file in bad_data, please add test: {file_name}"
        );
        seen_files.insert(file_name);
    }
    for expected_file in known_files {
        assert!(
            seen_files.contains(expected_file),
            "Expected file not found in bad_data directory: {expected_file}"
        );
    }
    for ending in KNOWN_ENDINGS {
        assert!(
            seen_files.iter().any(|name| name.ends_with(ending)),
            "Expected file not found in bad_data directory: ...{ending}"
        );
    }
}

#[test]
fn test_parquet_1481() {
    let err = read_file("PARQUET-1481.parquet").unwrap_err();
    assert_eq!(err.to_string(), "Parquet error: Unexpected Type -7");
}

#[test]
fn test_arrow_gh_41321() {
    let err = read_file("ARROW-GH-41321.parquet").unwrap_err();
    assert_eq!(
        err.to_string(),
        "External: Parquet argument error: Parquet error: Invalid or corrupted RLE bit width 254. Max allowed is 32"
    );
}

#[test]
fn test_arrow_gh_41317() {
    let err = read_file("ARROW-GH-41317.parquet").unwrap_err();
    assert_eq!(err.to_string(), "Parquet error: Expected list element type of I32 but got I16");
}

#[test]
fn test_gh_6229_dict_header() {
    let err = read_file(&bad_data_file_ending("-RS-GH-6229-DICTHEADER.parquet")).unwrap_err();
    let message = err.to_string();
    assert!(
        message.starts_with("External: Parquet argument error: Parquet error: Integer overflow:"),
        "unexpected error: {message}"
    );
}

#[test]
fn test_gh_6229_dict_levels() {
    let err = read_file(&bad_data_file_ending("-RS-GH-6229-LEVELS.parquet")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "External: Parquet argument error: Parquet error: Insufficient repetition levels read from column"
    );
}

#[test]
fn test_arrow_gh_45185_dict_levels() {
    let err = read_file("ARROW-GH-45185.parquet").unwrap_err();
    assert_eq!(
        err.to_string(),
        "External: Parquet argument error: Parquet error: first repetition level of batch must be 0"
    );
}

#[test]
fn test_arrow_gh_47662() {
    let err = read_file("ARROW-GH-47662.parquet").unwrap_err();
    assert_eq!(
        err.to_string(),
        "External: Parquet argument error: Parquet error: Invalid FIXED_LEN_BYTE_ARRAY PLAIN data page payload length: expected 400 bytes (100 values of 4 bytes), got 364"
    );
}

/// Reads the file and tries to return the total row count
/// Returns an error if the file is invalid
fn read_file(name: &str) -> Result<usize, ParquetError> {
    let path = bad_data_dir().join(name);
    println!("Reading file: {path:?}");

    let file = crate::support::open_file(&path);
    let reader = ArrowReaderBuilder::try_new(file)?.build()?;

    let mut num_rows = 0;
    for batch in reader {
        let batch = batch?;
        num_rows += batch.num_rows();
    }
    Ok(num_rows)
}

/// A file whose delta-encoded columns use blocks of another size than the writer's default
/// (2,048 values in 16 mini blocks instead of 128 in 4), compressed with zstd: the original read
/// such a file of its own writer; this one is written here with the same layout.
fn big_delta_file() -> Bytes {
    use teseladb_columns::array::{Int32Array, Int64Array, RecordBatch};
    use teseladb_columns::schema::{DataType, Field, Schema};
    use teseladb_parquet::format::arrow::ArrowWriter;
    use teseladb_parquet::format::basic::{Compression, Encoding, ZstdLevel};
    use teseladb_parquet::format::file::properties::DeltaBinaryPackedEncoderOptions;
    use teseladb_parquet::format::file::properties::WriterProperties;

    const ROWS: i64 = 7300;
    let schema = std::rc::Rc::new(Schema::new(vec![
        Field::new("int_col", DataType::Int32, false),
        Field::new("bigint_col", DataType::Int64, false),
    ]));
    // Values whose deltas change width from block to block.
    let ints = Int32Array::from_iter_values((0..ROWS).map(|i| ((i * i) % 100_003) as i32 - 50_000));
    let bigints = Int64Array::from_iter_values((0..ROWS).map(|i| i * i * i - (i << 20)));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![std::rc::Rc::new(ints), std::rc::Rc::new(bigints)],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_dictionary_enabled(false)
        .set_encoding(Encoding::DELTA_BINARY_PACKED)
        .set_delta_binary_packed_encoder_options(
            DeltaBinaryPackedEncoderOptions::try_new(2048, 16).unwrap(),
        )
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .build();
    let mut out = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut out, schema, Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
    Bytes::from(out)
}

#[test]
fn non_standard_delta_blocks() {
    let file = big_delta_file();
    use teseladb_parquet::format::arrow::arrow_reader::{RowSelection, RowSelector};

    let selectors = vec![RowSelector::skip(1000), RowSelector::select(5)];

    let selection: RowSelection = selectors.into();
    let reader = ArrowReaderBuilder::try_new(file.clone())
        .unwrap()
        .with_row_selection(selection)
        .build()
        .unwrap();

    let selected =
        concat_batches(&reader.schema(), &reader.collect::<Result<Vec<_>, _>>().unwrap()).unwrap();
    assert_eq!(selected.num_rows(), 5);

    let reader = ArrowReaderBuilder::try_new(file).unwrap().build().unwrap();
    let all =
        concat_batches(&reader.schema(), &reader.collect::<Result<Vec<_>, _>>().unwrap()).unwrap();
    assert_eq!(selected, all.slice(1000, 5));
}

#[test]
fn skip_unknown_types() {
    // test file contains a FileMetaData with unknown fields with
    // types not currently used by Parquet (uuid, set, map). The
    // parser should be able to skip these unknown fields without
    // erroring.
    let file = Bytes::from(new_types_metadata());
    ParquetMetaDataReader::decode_metadata(&file).unwrap();
}

/// The file metadata of the original's `new_types.bin`, in the compact protocol: version 1, a
/// schema of one element named `message`, no rows and no row groups, then fields of types the
/// format does not use: 1009 a UUID, 1010 a set of three `i32`, 1011 a map of one string to a
/// string, and 1012 an `i32`.
fn new_types_metadata() -> Vec<u8> {
    let mut m = Vec::new();
    m.extend_from_slice(&[0x15, 0x02]); // 1: i32 version = 1
    m.extend_from_slice(&[0x19, 0x1c]); // 2: list of one struct (the schema)
    m.extend_from_slice(&[0x48, 0x07]); //    4: binary name, 7 bytes
    m.extend_from_slice(b"message");
    m.push(0x00); //                       end of the schema element
    m.extend_from_slice(&[0x16, 0x00]); // 3: i64 num_rows = 0
    m.extend_from_slice(&[0x19, 0x0c]); // 4: list of no struct (row groups)
    m.extend_from_slice(&[0x0d, 0xe2, 0x0f]); // 1009 (long form): UUID
    for _ in 0..4 {
        m.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    }
    m.extend_from_slice(&[0x1a, 0x35, 0x02, 0x04, 0x06]); // 1010: set of 3 i32 = 1, 2, 3
    m.extend_from_slice(&[0x1b, 0x01, 0x88, 0x03]); // 1011: map of 1 binary → binary
    m.extend_from_slice(b"foo");
    m.push(0x03);
    m.extend_from_slice(b"bar");
    m.extend_from_slice(&[0x15, 0x06, 0x00]); // 1012: i32 = 3, end of the metadata
    m
}
