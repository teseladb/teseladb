//! What the tests of the archive's files share: a table, its documents, a written file and a driver of the scan
//! that answers its byte ranges from memory.
#![allow(dead_code, reason = "each test binary uses a part of it")]

use std::collections::HashMap;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::{DataType, Field, SchemaRef, TimeUnit};
use teseladb_keys::Hlc;
use teseladb_sql::archive::file::{ArchiveRow, FileHeader, FileLayout, WrittenFile, write_file};
use teseladb_sql::archive::{ArchiveScan, ArchiveScanStats, FileRead};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step};

/// The day the documents' dates start at, in milliseconds.
pub const DAY: i64 = 86_400_000;

/// The table `orders`: `_id` an integer, `createdAt` a date, `total` an integer, `country` a text.
pub fn table(with_country: bool) -> SchemaRef {
    let mut fields = vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("createdAt", DataType::Timestamp(TimeUnit::Millisecond, None), true),
        Field::new("total", DataType::Int64, true),
    ];
    if with_country {
        fields.push(Field::new("country", DataType::Utf8, true));
    }
    Rc::new(SqlSchema::new(fields, Source::Declared).table_schema())
}

/// Document `i`: created on day `i / 10`, a total of `i * 7 % 100`, from "ES" or "FR".
pub fn document(i: i64) -> Vec<u8> {
    Document::new()
        .with("_id", i)
        .with("createdAt", Value::DateTime(i / 10 * DAY))
        .with("total", i * 7 % 100)
        .with("country", if i % 2 == 0 { "ES" } else { "FR" })
        .to_bytes()
        .unwrap()
}

/// The key of document `i` in its range.
pub fn key(i: i64) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

/// Documents `ids` with their keys.
pub fn rows(ids: impl IntoIterator<Item = i64>) -> Vec<ArchiveRow> {
    ids.into_iter().map(|i| ArchiveRow { key: key(i), doc: document(i) }).collect()
}

/// The header of a file of the span `[k, l)` read at mark 50.
pub fn header() -> FileHeader {
    FileHeader {
        mark: Hlc { physical: 50, logical: 0 },
        span: (b"k".to_vec(), b"l".to_vec()),
        collection: 7,
        schema_version: 1,
        field: "createdAt".into(),
    }
}

/// A file of documents `ids` of the table `schema`, in row groups of `group_rows` and pages of `page_rows`.
pub fn written(
    schema: &SchemaRef,
    ids: impl IntoIterator<Item = i64>,
    group_rows: usize,
    page_rows: usize,
) -> WrittenFile {
    write_file(schema, &header(), rows(ids), FileLayout { row_group_rows: group_rows, page_rows })
        .unwrap()
}

/// The read of the file `object` of `bytes` bytes for keys `keys`.
pub fn read_of(object: &str, bytes: usize, keys: (&[u8], &[u8])) -> FileRead {
    FileRead {
        entry: 1,
        object: object.into(),
        keys: (keys.0.to_vec(), keys.1.to_vec()),
        window: (0, 100 * DAY),
        file_mark: Hlc { physical: 50, logical: 0 },
        schema_version: 1,
        bytes: bytes as u64,
        rows: None,
        checksum: None,
    }
}

/// What a run of a scan gave.
pub struct Run {
    /// Its batches.
    pub batches: Vec<RecordBatch>,
    /// The ranges it asked for, as (file, offset, length).
    pub requests: Vec<(String, u64, u32)>,
    /// Its pruning.
    pub stats: ArchiveScanStats,
    /// The error it ended with.
    pub error: Option<String>,
}

/// Runs `scan` to its end, answering its reads from `store`.
pub fn run(scan: ArchiveScan, store: &HashMap<String, Vec<u8>>) -> Run {
    run_in(scan, store, &StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX)))
}

/// Runs `scan` to its end in `env`, answering its reads from `store`.
pub fn run_in(mut scan: ArchiveScan, store: &HashMap<String, Vec<u8>>, env: &StatementEnv) -> Run {
    let mut inputs = Inputs::new(0);
    let mut out = Run {
        batches: Vec::new(),
        requests: Vec::new(),
        stats: ArchiveScanStats::default(),
        error: None,
    };
    for _ in 0..1_000_000 {
        let mut budget = Budget::new(1 << 20);
        match scan.step(&mut budget, &mut inputs, env) {
            Step::Output(batch) => out.batches.push(batch),
            Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, .. }) => {
                out.requests.push((file.to_string(), offset, len));
                let result = match store.get(file.as_ref()) {
                    Some(bytes) => {
                        let end = (offset as usize + len as usize).min(bytes.len());
                        IoResult::Bytes(bytes[offset as usize..end].to_vec())
                    }
                    None => IoResult::Failed { code: 1, message: format!("no object {file}") },
                };
                inputs.complete_io(result);
            }
            Step::NeedIo(other) => panic!("an archive scan asked for {other:?}"),
            Step::Yield => {}
            Step::Done => break,
            Step::Failed(e) => {
                out.error = Some(e.to_string());
                break;
            }
            Step::NeedInput(_) => panic!("an archive scan has no input"),
        }
    }
    out.stats = scan.stats();
    out
}

/// The `_id` of every row of `batches`, sorted.
pub fn ids(batches: &[RecordBatch]) -> Vec<i64> {
    let mut ids: Vec<i64> = batches
        .iter()
        .flat_map(|b| {
            let column = b.column_by_name("_id").unwrap();
            let column =
                column.as_any().downcast_ref::<teseladb_columns::array::Int64Array>().unwrap();
            column.values().to_vec()
        })
        .collect();
    ids.sort_unstable();
    ids
}
