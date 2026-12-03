//! What a batch costs to cross an exchange, a row of it in nanoseconds (025 campaign, 0.3.0).
//!
//! A batch crosses the frontier between two stages as bytes: its sender encodes it, its receiver checks the bytes
//! and builds the batch again in its own memory. This example measures the three steps over batches like those of
//! the operator queries, four ways: as rows in the row format, each after its length, which is how a batch crossed
//! until the 0.3.0 campaign; through the codec of the exchange and the spills as it is now, units of columns
//! (`teseladb_sqlexec::spill`); as a message of the exchange format of columns alone (`teseladb_columns::ipc`),
//! whose reader checks every length and every array; and the floor of any encoding that keeps the columns as they
//! are, the buffers of the arrays copied into the frame and copied out.
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example exchange_floor
//! ```

use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{Array, ArrayRef, Float64Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{Field, Schema};
use teseladb_columns::ipc::{StreamItem, StreamReader, batch_messages, schema_message};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlexec::operator::{IoResult, SpillFile};
use teseladb_sqlexec::spill::{ReadStep, SpillCodec, SpillReader};

const ROWS: usize = 8192;
const BATCHES: usize = 245;
const DEVICES: [&str; 4] = ["mobile", "desktop", "tablet", "tv"];
const COUNTRIES: [&str; 6] = ["ES", "FR", "PT", "IT", "DE", "UK"];

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn ints(seed: u64) -> ArrayRef {
    Rc::new(Int64Array::from_iter_values(
        (0..ROWS as u64).map(|n| (mix(seed ^ n) % 1_000_000) as i64),
    ))
}

fn doubles(seed: u64) -> ArrayRef {
    Rc::new(Float64Array::from_iter_values(
        (0..ROWS as u64).map(|n| (mix(seed ^ n) % 100_000) as f64 / 100.0),
    ))
}

fn texts(seed: u64, of: &[&str]) -> ArrayRef {
    Rc::new(StringArray::from_iter_values(
        (0..ROWS as u64).map(|n| of[(mix(seed ^ n) % of.len() as u64) as usize]),
    ))
}

fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
    let fields: Vec<Field> = columns
        .iter()
        .map(|(name, array)| Field::new(*name, array.data_type().clone(), true))
        .collect();
    let arrays = columns.into_iter().map(|(_, array)| array).collect();
    RecordBatch::try_new(Rc::new(Schema::new(fields)), arrays).expect("a batch")
}

/// The fastest of five passes of `pass` over every batch, a row in nanoseconds.
fn fastest(mut pass: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..BATCHES {
            pass();
        }
        best = best.min(start.elapsed().as_nanos() as f64 / (BATCHES * ROWS) as f64);
    }
    best
}

/// The batch of the rows of `bytes`, as the receiver of an exchange builds it.
fn decoded(codec: &SpillCodec, bytes: &[u8]) -> RecordBatch {
    let mut reader = SpillReader::new(SpillFile(0), 1);
    let _ = reader.advance(codec, None).expect("a request");
    match reader.advance(codec, Some(IoResult::Bytes(bytes.to_vec()))).expect("rows") {
        ReadStep::Batch(Some(batch)) => batch,
        _ => panic!("a frame holds whole rows"),
    }
}

/// The rows of `batch` in the row format, each after its length.
fn rows_encode(converter: &RowConverter, batch: &RecordBatch, out: &mut Vec<u8>) {
    let rows = converter.convert_columns(batch.columns()).expect("rows");
    for row in rows.iter() {
        let data = row.data();
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
}

/// Each row of `bytes`, by its length.
fn rows_of(bytes: &[u8]) -> Vec<&[u8]> {
    let mut rows = Vec::new();
    let mut rest = bytes;
    while rest.len() >= 4 {
        let len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        rows.push(&rest[4..4 + len]);
        rest = &rest[4 + len..];
    }
    rows
}

/// The arrays of the rows of `bytes`.
fn rows_decode(converter: &RowConverter, bytes: &[u8]) -> Vec<ArrayRef> {
    let parser = converter.parser();
    converter.convert_rows(rows_of(bytes).into_iter().map(|row| parser.parse(row))).expect("arrays")
}

/// Appends `batch` to `out` as the messages of the exchange format of columns: its dictionaries and the batch.
fn stream_encode(batch: &RecordBatch, out: &mut Vec<u8>) {
    for message in batch_messages(batch).expect("the messages of a batch") {
        message.encapsulate(out);
    }
}

/// The batch of the messages `bytes`, read by a reader that already holds the schema: every length and every
/// array checked.
fn stream_decode(reader: &mut StreamReader, bytes: &[u8]) -> RecordBatch {
    reader.push(bytes);
    match reader.next_item().expect("a stream") {
        Some(StreamItem::Batch(batch)) => batch,
        _ => panic!("the messages hold a batch"),
    }
}

/// A reader of batches of `batch`'s schema, which it has read.
fn stream_reader(batch: &RecordBatch) -> StreamReader {
    let mut schema = Vec::new();
    schema_message(&batch.schema()).expect("a schema").encapsulate(&mut schema);
    let mut reader = StreamReader::default();
    reader.push(&schema);
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Schema(_)))));
    reader
}

/// The buffers of every column of `batch`, copied into one frame and copied out of it: the two copies any
/// encoding pays to move a batch to memory of its receiver.
fn copy_buffers(batch: &RecordBatch, frame: &mut Vec<u8>) -> usize {
    frame.clear();
    let mut lengths = Vec::new();
    for column in batch.columns() {
        let data = column.to_data();
        for buffer in data.buffers() {
            frame.extend_from_slice(buffer.as_slice());
            lengths.push(buffer.len());
        }
        if let Some(nulls) = data.nulls() {
            frame.extend_from_slice(nulls.validity());
            lengths.push(nulls.validity().len());
        }
    }
    let mut at = 0;
    let mut out = 0;
    for len in lengths {
        let copy = frame[at..at + len].to_vec();
        out += black_box(copy).len();
        at += len;
    }
    out
}

fn measure(name: &str, batch: &RecordBatch) {
    let mut frame = Vec::new();
    copy_buffers(batch, &mut frame);
    println!("-- {name}: {:.0} bytes a row in its buffers", frame.len() as f64 / ROWS as f64);
    let floor = fastest(|| {
        black_box(copy_buffers(black_box(batch), &mut frame));
    });

    // As rows in the row format.
    let fields =
        batch.schema().fields().iter().map(|f| SortField::new(f.data_type().clone())).collect();
    let converter = RowConverter::new(fields).expect("a converter");
    let mut rows = Vec::new();
    rows_encode(&converter, batch, &mut rows);
    let mut out = Vec::with_capacity(rows.len());
    let encode = fastest(|| {
        out.clear();
        rows_encode(&converter, black_box(batch), &mut out);
        black_box(out.len());
    });
    let check = fastest(|| {
        for row in rows_of(black_box(&rows)) {
            converter.check_row(row).expect("a row");
        }
    });
    let decode = fastest(|| {
        black_box(rows_decode(&converter, black_box(&rows)));
    });
    let as_rows = encode + check + decode;
    println!(
        "   rows in the row format ({:.0} bytes a row):  encode {encode:6.2}   check {check:6.2}   decode \
         {decode:6.2}   the three {as_rows:6.2} ns a row",
        rows.len() as f64 / ROWS as f64
    );

    // Through the codec of the exchange and the spills.
    let codec = SpillCodec::try_new(batch.schema()).expect("a codec");
    let mut units = Vec::new();
    codec.encode_into(batch, &mut units).expect("encodes");
    assert_eq!(&decoded(&codec, &units), batch, "the batch comes back as it went");
    // The rows of an operator's step are often a slice of a batch.
    let slice = batch.slice(1, ROWS - 1);
    let encode = fastest(|| {
        out.clear();
        codec.encode_into(black_box(batch), &mut out).expect("encodes");
        black_box(out.len());
    });
    let encode_slice = fastest(|| {
        out.clear();
        codec.encode_into(black_box(&slice), &mut out).expect("encodes");
        black_box(out.len());
    });
    let check = fastest(|| codec.check_rows(black_box(&units)).expect("whole units"));
    let decode = fastest(|| {
        black_box(decoded(&codec, black_box(&units)));
    });
    let as_units = encode + check + decode;
    println!(
        "   the codec, units of columns ({:.0} bytes a row): encode {encode:6.2} (a slice {encode_slice:6.2})   \
         check {check:6.2}   decode {decode:6.2}   the three {as_units:6.2} ns a row",
        units.len() as f64 / ROWS as f64
    );

    // As a message of the exchange format of columns alone.
    let mut reader = stream_reader(batch);
    let mut messages = Vec::new();
    stream_encode(batch, &mut messages);
    assert_eq!(
        &stream_decode(&mut reader, &messages),
        batch,
        "the batch comes back from its messages"
    );
    let stream_out = fastest(|| {
        out.clear();
        stream_encode(black_box(batch), &mut out);
        black_box(out.len());
    });
    let stream_in = fastest(|| {
        black_box(stream_decode(&mut reader, black_box(&messages)));
    });
    println!(
        "   a message of columns alone: encode {stream_out:6.2}   decode {stream_in:6.2}   the two {:6.2} ns a row",
        stream_out + stream_in
    );
    println!(
        "   its buffers copied in and out {floor:6.2} ns a row; for ten million rows {:.0} ms as rows, {:.0} ms \
         through the codec and {:.0} ms as buffers",
        as_rows * 10.0,
        as_units * 10.0,
        floor * 10.0
    );
}

fn main() {
    println!("{BATCHES} batches of {ROWS} rows, the fastest of five passes");
    measure(
        "user_id and amount (the probe side of a join, an aggregation)",
        &batch(vec![("user_id", ints(1)), ("amount", doubles(2))]),
    );
    measure(
        "user_id and device (a distinct)",
        &batch(vec![("user_id", ints(3)), ("device", texts(4, &DEVICES))]),
    );
    measure(
        "_id, country and amount (a sort, a window)",
        &batch(vec![("_id", ints(5)), ("country", texts(6, &COUNTRIES)), ("amount", doubles(7))]),
    );
}
