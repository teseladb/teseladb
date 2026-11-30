//! Damaged bytes of a stream of the exchange format give a batch or an error, never a panic (025 FR-092): read
//! whole or pushed in pieces as they arrive.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{
    ArrayRef, Int32DictionaryArray, Int64Array, RecordBatch, StringArray, StringViewArray,
};
use teseladb_columns::ipc::{StreamReader, StreamWriter};
use teseladb_columns::schema::{DataType, Field, Schema};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };

fn stream() -> Vec<u8> {
    let columns: Vec<ArrayRef> = vec![
        Rc::new(Int64Array::from(vec![Some(1), None, Some(3)])),
        Rc::new(StringArray::from(vec![Some("a"), Some("bc"), None])),
        Rc::new(StringViewArray::from(vec![Some("a view longer than twelve"), None, Some("x")])),
        Rc::new(vec!["p", "q", "p"].into_iter().collect::<Int32DictionaryArray>()),
    ];
    let fields: Vec<Field> = ["n", "s", "v", "d"]
        .iter()
        .zip(&columns)
        .map(|(n, c)| Field::new(*n, c.data_type().clone(), true))
        .collect();
    let batch = RecordBatch::try_new(Rc::new(Schema::new(fields)), columns).unwrap();
    let mut out = Vec::new();
    let mut w = StreamWriter::try_new(batch.schema(), &mut out).unwrap();
    w.write(&batch, &mut out).unwrap();
    w.finish(&mut out);
    out
}

/// A stream of one column of numbers in two batches: the seed with the fewest bytes, for the mutations to hit
/// its headers more often.
fn short_stream() -> Vec<u8> {
    let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
    let mut out = Vec::new();
    let mut w = StreamWriter::try_new(Rc::clone(&schema), &mut out).unwrap();
    for values in [vec![Some(1), None], vec![Some(-1)]] {
        let column: ArrayRef = Rc::new(Int64Array::from(values));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![column]).unwrap();
        w.write(&batch, &mut out).unwrap();
    }
    w.finish(&mut out);
    out
}

fn read_all(bytes: &[u8]) {
    let mut r = StreamReader::new(1 << 20);
    r.push(bytes);
    for _ in 0..16 {
        match r.next_item() {
            Ok(Some(teseladb_columns::ipc::StreamItem::End)) | Ok(None) | Err(_) => return,
            Ok(Some(_)) => {}
        }
    }
}

/// Pushes `bytes` in pieces cut at random, reading what each piece completes, as the stream arrives from a
/// connection.
fn read_in_pieces(rng: &mut StdRng, bytes: &[u8]) {
    let mut r = StreamReader::new(1 << 20);
    let mut at = 0;
    let mut items = 0;
    while at < bytes.len() {
        let len = rng.random_range(1..=(bytes.len() - at).min(64));
        r.push(&bytes[at..at + len]);
        at += len;
        loop {
            match r.next_item() {
                Ok(Some(teseladb_columns::ipc::StreamItem::End)) | Err(_) => return,
                Ok(None) => break,
                Ok(Some(_)) => {
                    items += 1;
                    if items > 64 {
                        return;
                    }
                }
            }
        }
    }
}

/// The validation of an array refuses, without a panic, offsets that are not whole values.
#[test]
fn offsets_of_a_partial_value_are_an_error_of_the_validation() {
    use teseladb_columns::buffer::Buffer;
    use teseladb_columns::data::ArrayData;
    let offsets = Buffer::from(vec![0u8, 0, 0, 0, 1, 0, 0, 0, 7]);
    let values = Buffer::from(b"a".to_vec());
    let got = ArrayData::try_new(DataType::Utf8, 1, None, 0, vec![offsets, values], Vec::new());
    assert!(got.is_err());
}

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

#[test]
fn damaged_streams_give_a_batch_or_an_error() {
    let streams = [stream(), short_stream()];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4950_4331,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let good = fuzz::pick(rng, &streams);
            let other = fuzz::pick(rng, &streams);
            let bytes = fuzz::damage(rng, good, 6, other);
            if rng.random_bool(0.5) {
                read_all(&bytes);
            } else {
                read_in_pieces(rng, &bytes);
            }
        },
    );
}

#[test]
fn random_bytes_after_a_marker_give_an_error_or_wait() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4950_4332,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let tail = fuzz::random_bytes(rng, 256);
            let mut bytes = vec![0xFF, 0xFF, 0xFF, 0xFF];
            bytes.extend_from_slice(
                &u32::try_from(tail.len().next_multiple_of(8)).unwrap().to_le_bytes(),
            );
            bytes.extend_from_slice(&tail);
            read_all(&bytes);
        },
    );
}
