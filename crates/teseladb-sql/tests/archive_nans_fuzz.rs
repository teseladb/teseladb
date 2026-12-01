//! The footer record of an archived file's NaNs (`teseladb.nans`, 025 T240, FR-092) against random columns and
//! damaged records: files of a double column whose row groups hold numbers, both zeros, NaNs of any sign and
//! payload, and nulls, written by the archive and their footer read back. The least and the greatest value of each
//! row group, from the statistics and the record, are those of its rows, bit for bit, in the order of `min` and
//! `max`. With the record's text rewritten in place (random characters, its bounds swapped, a bound that is a number,
//! another row group), nothing panics, a row group without a NaN still answers from its statistics alone, and an
//! answer is never a least value above the greatest. Reading the answers holds at most a bound proportional to the
//! file.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod archive_support;

use std::rc::Rc;
use std::time::Instant;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, ArrayRef, Float64Array};
use teseladb_columns::datatypes::{DataType, Field, SchemaRef, TimeUnit};
use teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use teseladb_sql::archive::bounds::row_group_min_max;
use teseladb_sql::archive::file::{ArchiveRow, FileLayout, META_NANS, write_file};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

use archive_support::{header, key};

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 2 } else { 300 };
const GROUP: usize = 6;
const GROUPS: usize = 4;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn table() -> SchemaRef {
    let fields = vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("createdAt", DataType::Timestamp(TimeUnit::Millisecond, None), true),
        Field::new("score", DataType::Float64, true),
    ];
    Rc::new(SqlSchema::new(fields, Source::Declared).table_schema())
}

/// A score: a number, a zero of either sign, a NaN of either sign and any payload, or none.
fn score(rng: &mut StdRng, nans: bool) -> Option<f64> {
    match rng.random_range(0..6u8) {
        0 => None,
        1 => Some(*fuzz::pick(rng, &[-0.0, 0.0])),
        2 | 3 if nans => {
            let sign = if rng.random_bool(0.5) { 0x8000_0000_0000_0000 } else { 0 };
            let payload = rng.random_range(1..(1u64 << 51));
            Some(f64::from_bits(sign | 0x7ff8_0000_0000_0000 | payload))
        }
        _ => Some(rng.random_range(-1000..1000i64) as f64 / 8.0),
    }
}

/// The scores of every row, by row group, and the file they make.
fn file(rng: &mut StdRng) -> (Vec<Vec<Option<f64>>>, Vec<u8>) {
    let groups: Vec<Vec<Option<f64>>> = (0..GROUPS)
        .map(|_| {
            let nans = rng.random_bool(0.6);
            (0..GROUP).map(|_| score(rng, nans)).collect()
        })
        .collect();
    let rows = groups
        .iter()
        .flatten()
        .enumerate()
        .map(|(i, score)| {
            let i = i as i64;
            let doc = Document::new()
                .with("_id", i)
                .with("createdAt", Value::DateTime(i))
                .with("score", score.map_or(Value::Null, Value::Double))
                .to_bytes()
                .expect("a document");
            ArchiveRow { key: key(i), doc }
        })
        .collect();
    let layout = FileLayout { row_group_rows: GROUP, page_rows: 3 };
    let written = write_file(&table(), &header(), rows, layout).expect("a file");
    (groups, written.bytes)
}

/// The least and the greatest score of a row group, in total order, bit for bit.
fn oracle(scores: &[Option<f64>]) -> Option<(u64, u64)> {
    let values = scores.iter().flatten();
    let lo = values.clone().min_by(|a, b| a.total_cmp(b))?;
    let hi = values.max_by(|a, b| a.total_cmp(b))?;
    Some((lo.to_bits(), hi.to_bits()))
}

fn value(array: &ArrayRef) -> Option<f64> {
    let a = array.as_any().downcast_ref::<Float64Array>().expect("doubles");
    (!a.is_null(0)).then(|| a.value(0))
}

/// What a row group answers: its least and greatest value (each `None` when NULL), or `None` when it does not answer.
type Answer = Option<(Option<f64>, Option<f64>)>;

/// The answer of each row group, with what reading them held.
fn answers(bytes: &[u8]) -> Option<Vec<Answer>> {
    let reader = ParquetRecordBatchReaderBuilder::try_new(teseladb_parquet::bytes::Bytes::from(
        bytes.to_vec(),
    ))
    .ok()?;
    let (metadata, schema) = (reader.metadata(), reader.schema());
    let (out, peak) = peak_bytes(|| {
        (0..GROUPS + 1)
            .map(|group| {
                row_group_min_max(metadata, schema, group, "score")
                    .map(|(lo, hi)| (value(&lo), value(&hi)))
            })
            .collect::<Vec<_>>()
    });
    assert_bounded(peak, bytes.len(), 8, 1 << 20, "the answers of a file's row groups");
    Some(out)
}

/// Where the record's text is in the file's bytes, and the text.
fn record(bytes: &[u8]) -> Option<(usize, String)> {
    let reader = ParquetRecordBatchReaderBuilder::try_new(teseladb_parquet::bytes::Bytes::from(
        bytes.to_vec(),
    ))
    .ok()?;
    let kv = reader.metadata().file_metadata().key_value_metadata()?;
    let text = kv.iter().find(|kv| kv.key == META_NANS)?.value.clone()?;
    let at = bytes.windows(text.len()).rposition(|w| w == text.as_bytes())?;
    Some((at, text))
}

#[test]
fn each_row_group_answers_the_least_and_greatest_of_its_rows_nans_included() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4e41_4e31,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (groups, bytes) = file(rng);
            let answers = answers(&bytes).expect("the footer reads");
            assert!(answers[GROUPS].is_none(), "no such row group");
            for (group, scores) in groups.iter().enumerate() {
                let Some((lo, hi)) = answers[group] else {
                    continue;
                };
                let got = lo.zip(hi).map(|(lo, hi)| (lo.to_bits(), hi.to_bits()));
                assert_eq!(got, oracle(scores), "row group {group}: {scores:?}");
            }
            let any_nan = groups.iter().flatten().flatten().any(|v| v.is_nan());
            assert_eq!(record(&bytes).is_some(), any_nan, "the record is there when a NaN is");
        },
    );
}

/// `text` rewritten in place, its length kept.
fn rewritten(rng: &mut StdRng, text: &str) -> String {
    let mut entries: Vec<String> = text.split(';').map(str::to_owned).collect();
    let pick = rng.random_range(0..entries.len());
    let parts: Vec<String> = entries[pick].split(':').map(str::to_owned).collect();
    match rng.random_range(0..4u8) {
        0 => {
            const CHARS: &[u8] = b"0123456789abcdef:;x-";
            let mut bytes = text.as_bytes().to_vec();
            for _ in 0..rng.random_range(1..4u8) {
                let at = rng.random_range(0..bytes.len());
                bytes[at] = *fuzz::pick(rng, CHARS);
            }
            return String::from_utf8(bytes).expect("ASCII");
        }
        1 if parts.len() == 4 => {
            entries[pick] = format!("{}:{}:{}:{}", parts[0], parts[1], parts[3], parts[2]);
        }
        2 if parts.len() == 4 => {
            // A bound that is a number, not a NaN.
            entries[pick] = format!("{}:{}:3ff0000000000000:{}", parts[0], parts[1], parts[3]);
        }
        _ if parts.len() == 4 && parts[0].len() == 1 => {
            let other = (parts[0].as_bytes()[0] - b'0' + 1) % GROUPS as u8;
            entries[pick] = format!("{other}:{}:{}:{}", parts[1], parts[2], parts[3]);
        }
        _ => {}
    }
    entries.join(";")
}

#[test]
fn a_rewritten_record_never_gives_a_least_value_above_the_greatest() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4e41_4e32,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (groups, mut bytes) = file(rng);
            let Some((at, text)) = record(&bytes) else {
                return;
            };
            let new = rewritten(rng, &text);
            assert_eq!(new.len(), text.len());
            bytes[at..at + new.len()].copy_from_slice(new.as_bytes());
            let Some(answers) = answers(&bytes) else {
                return;
            };
            for (group, scores) in groups.iter().enumerate() {
                let Some((Some(lo), Some(hi))) = answers[group] else {
                    continue;
                };
                assert!(lo.total_cmp(&hi).is_le(), "row group {group}: {lo:?} above {hi:?}");
                if !scores.iter().flatten().any(|v| v.is_nan()) {
                    // The record is not asked for a row group without a NaN.
                    assert_eq!(
                        Some((lo.to_bits(), hi.to_bits())),
                        oracle(scores),
                        "row group {group}"
                    );
                }
            }
        },
    );
}
