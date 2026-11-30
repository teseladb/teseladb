//! What the tests of the format share: a small file written by the node's writer.
#![allow(dead_code, reason = "each test binary uses a part of it")]

use std::rc::Rc;

use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::basic::{Compression, ZstdLevel};
use teseladb_parquet::format::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
use teseladb_parquet::format::file::properties::{EnabledStatistics, WriterProperties};
use teseladb_parquet::format::file::writer::SerializedFileWriter;
use teseladb_parquet::format::schema::parser::parse_message_type;

/// The schema of the test file: a required key, an optional name and an optional score.
pub const SCHEMA: &str = "
    message archive {
        REQUIRED INT64 key;
        OPTIONAL BYTE_ARRAY name (UTF8);
        OPTIONAL DOUBLE score;
    }";

/// Rows per row group of the test file.
pub const ROWS_PER_GROUP: i64 = 1000;

/// Row groups of the test file.
pub const GROUPS: i64 = 3;

/// The name of row `key`: one in seven has none.
pub fn name_of(key: i64) -> Option<String> {
    (key % 7 != 0).then(|| format!("name-{}", key % 50))
}

/// The score of row `key`: one in five has none.
pub fn score_of(key: i64) -> Option<f64> {
    (key % 5 != 0).then(|| key as f64 / 4.0)
}

/// The writer's properties of the test file: zstd, statistics per page, Bloom filters.
pub fn properties() -> Rc<WriterProperties> {
    Rc::new(
        WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .set_statistics_enabled(EnabledStatistics::Page)
            .set_bloom_filter_enabled(true)
            .set_data_page_row_count_limit(100)
            .set_write_batch_size(50)
            .build(),
    )
}

// The files of the tests, the same helpers the crate's own tests use: the format's shared test files (from
// `PARQUET_TEST_DATA`) and scratch files.
#[path = "../../src/format/util/test_common/file_util.rs"]
mod file_util;

#[allow(unused_imports, reason = "each test binary uses a part of it")]
pub use file_util::{TempDir, get_test_file, get_test_path, parquet_test_data, tempfile};

/// The bytes of the file at `path`, read whole (outside the crate a `File` is no `ChunkReader`).
pub fn open_file(path: impl AsRef<std::path::Path>) -> Bytes {
    let path = path.as_ref();
    match std::fs::read(path) {
        Ok(bytes) => Bytes::from(bytes),
        Err(e) => panic!("cannot read {}: {e}", path.display()),
    }
}

/// The bytes of the test file:`GROUPS` row groups of `ROWS_PER_GROUP` rows, keys from 0 up.
pub fn test_file() -> Bytes {
    let schema = Rc::new(parse_message_type(SCHEMA).unwrap());
    let mut out = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut out, schema, properties()).unwrap();
    for group in 0..GROUPS {
        let keys: Vec<i64> = (group * ROWS_PER_GROUP..(group + 1) * ROWS_PER_GROUP).collect();
        let mut row_group = writer.next_row_group().unwrap();

        let mut column = row_group.next_column().unwrap().unwrap();
        column.typed::<Int64Type>().write_batch(&keys, None, None).unwrap();
        column.close().unwrap();

        let mut column = row_group.next_column().unwrap().unwrap();
        let names: Vec<ByteArray> =
            keys.iter().filter_map(|k| name_of(*k)).map(|n| ByteArray::from(n.as_str())).collect();
        let defs: Vec<i16> = keys.iter().map(|k| i16::from(name_of(*k).is_some())).collect();
        column.typed::<ByteArrayType>().write_batch(&names, Some(&defs), None).unwrap();
        column.close().unwrap();

        let mut column = row_group.next_column().unwrap().unwrap();
        let scores: Vec<f64> = keys.iter().filter_map(|k| score_of(*k)).collect();
        let defs: Vec<i16> = keys.iter().map(|k| i16::from(score_of(*k).is_some())).collect();
        column.typed::<DoubleType>().write_batch(&scores, Some(&defs), None).unwrap();
        column.close().unwrap();

        row_group.close().unwrap();
    }
    writer.close().unwrap();
    Bytes::from(out)
}
