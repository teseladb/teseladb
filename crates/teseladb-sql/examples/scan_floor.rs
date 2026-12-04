//! What reading a table by its column blocks costs for each row, by how many rows a block holds, and what the same
//! values cost as plain buffers (025 campaign, 3-12-2026). A node keeps a column block beside each block of
//! documents, about a hundred rows, and reading ten million rows of two columns took 366 ms before any operator ran
//! (profiled pass t2-all). This says how much of that is paid for each block and how much for each value, in one
//! thread and without the node: the blocks are built here from documents shaped as the campaign's events.
//!
//!     cargo run --release -p teseladb-sql --example scan_floor [rows]

use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{Float64Array, Int64Array, StringArray};
use teseladb_columns::buffer::{BooleanBuffer, Buffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::compute::filter_record_batch;
use teseladb_columns::compute::ord::cmp::gt;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_sql::source::{BatchDecoder, CellFilter, Marks};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::Operator;

/// The rows of a batch the decoder gives.
const BATCH_ROWS: usize = 8192;
/// The rows of a stretch of plain buffers.
const STRETCH_ROWS: usize = 65_536;
/// The passes timed for each measure, of which the fastest counts.
const PASSES: usize = 5;

const DEVICES: [&str; 5] = ["desktop", "mobile", "tablet", "tv", "watch"];

/// A number that follows `n` without order, the same on every machine.
fn mixed(n: u64) -> u64 {
    let mut z = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The country of event `n`: one of 200 codes of two letters.
fn country(n: u64) -> String {
    let code = (mixed(n) >> 40) % 200;
    let letters = [b'A' + (code / 26) as u8, b'A' + (code % 26) as u8];
    String::from_utf8_lossy(&letters).into_owned()
}

/// The amount of event `n`: from 0.00 to 999.99.
fn amount(n: u64) -> f64 {
    ((mixed(n ^ 0x55) >> 32) % 100_000) as f64 / 100.0
}

/// The user of event `n`: one of a million.
fn user(n: u64) -> i64 {
    (mixed(n ^ 0xaa) % 1_000_000) as i64 + 1
}

/// Event `n` as its stored document: eight fields, as the campaign's table.
fn event(n: u64) -> Vec<u8> {
    let mix = mixed(n ^ 0x33);
    Document::new()
        .with("_id", n as i64 + 1)
        .with("user_id", user(n))
        .with("session_id", (mix % 2_000_000) as i64 + 1)
        .with("ts", Value::DateTime(1_700_000_000_000 + (mix >> 20) as i64 % 31_536_000_000))
        .with("country", country(n))
        .with("device", DEVICES[(mix >> 44) as usize % DEVICES.len()])
        .with("amount", amount(n))
        .with("qty", Value::Int32(1 + (mix >> 56) as i32 % 9))
        .to_bytes()
        .expect("a document")
}

/// The column blocks of `rows` events, `each` rows a block, written with `pieces`.
fn blocks(rows: usize, each: usize, pieces: Pieces) -> Vec<Vec<u8>> {
    let mut out = Vec::with_capacity(rows / each + 1);
    let mut builder = ColumnsBuilder::with_pieces(pieces);
    for n in 0..rows {
        let bytes = event(n as u64);
        builder.add(RawDoc::from_bytes(&bytes).expect("a document that reads"));
        if (n + 1) % each == 0 || n + 1 == rows {
            let full = std::mem::replace(&mut builder, ColumnsBuilder::with_pieces(pieces));
            out.push(full.finish().expect("a column block"));
        }
    }
    out
}

fn schema_of(fields: &[(&str, DataType)]) -> SchemaRef {
    Rc::new(Schema::new(
        fields.iter().map(|(name, kind)| Field::new(*name, kind.clone(), true)).collect::<Vec<_>>(),
    ))
}

/// The nanoseconds of the fastest of [`PASSES`] calls of `pass`, which gives the rows it read.
fn fastest(mut pass: impl FnMut() -> usize) -> (f64, usize) {
    let mut best = f64::MAX;
    let mut rows = 0;
    for _ in 0..PASSES {
        let started = Instant::now();
        rows = pass();
        best = best.min(started.elapsed().as_nanos() as f64);
    }
    (best, rows)
}

fn say(what: &str, nanos: f64, rows: usize) {
    let each = nanos / rows as f64;
    println!("{what:<58} {each:7.2} ns a row  {:7.1} ms for ten million rows", each * 10.0);
}

/// Reads `want` from `blocks` as a scan does: asks each block whether it serves the columns, opens it and decodes
/// it into batches.
fn read_blocks(blocks: &[Vec<u8>], schema: &SchemaRef, want: &[&str]) -> usize {
    let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
    let (mut rows, mut pending) = (0, 0);
    for block in blocks {
        let docs = ColumnsView::serves(block, want).expect("a block that serves the columns");
        let view = ColumnsView::checked(block).expect("a block that reads");
        decoder.push_columns(&view).expect("columns for every field");
        pending += docs;
        if pending >= BATCH_ROWS {
            rows += black_box(decoder.finish().expect("a batch")).num_rows();
            pending = 0;
        }
    }
    rows + black_box(decoder.finish().expect("a batch")).num_rows()
}

/// What a scan does with each block when the statement's filter is asked of its cells: the documents `filter`
/// keeps are marked, and those of a block it leaves at most one in `most` of become rows one by one; a block with a
/// column that must be walked goes to its arrays whole. The rows read and the rows that became rows.
fn filter_blocks(
    blocks: &[Vec<u8>],
    schema: &SchemaRef,
    want: &[&str],
    (filter, most): (&CellFilter, usize),
) -> (usize, usize) {
    let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
    let mut keep = Marks::default();
    let (mut rows, mut kept) = (0, 0);
    for block in blocks {
        rows += ColumnsView::serves(block, want).expect("a block that serves the columns");
        let view = ColumnsView::checked(block).expect("a block that reads");
        // As a scan does: the filter is asked only of a block whose columns are all read at their place.
        let asked =
            decoder.reads_at_place(&view).then(|| filter.select(&view, &mut keep)).flatten();
        match asked {
            Some(some) if some * most <= view.docs() => {
                decoder.push_columns_where(&view, &keep).expect("columns for every field");
                kept += some;
            }
            _ => {
                decoder.push_columns(&view).expect("columns for every field");
                kept += view.docs();
            }
        }
    }
    black_box(decoder.finish().expect("a batch"));
    (rows, kept)
}

/// Only the marks of the documents `filter` keeps of each block, as a scan asks for them: no document becomes a
/// row. The rows read.
fn mark_blocks(blocks: &[Vec<u8>], want: &[&str], filter: &CellFilter) -> usize {
    let mut keep = Marks::default();
    let mut rows = 0;
    for block in blocks {
        rows += ColumnsView::serves(block, want).expect("a block that serves the columns");
        let view = ColumnsView::checked(block).expect("a block that reads");
        black_box(filter.select(&view, &mut keep));
    }
    rows
}

/// The other way of a filter on `amount`: every block to its arrays whole, a batch a block, and then what the
/// plan's filter does at the least with each, the comparison over the column and the rows it keeps of every column.
fn whole_then_filtered(blocks: &[Vec<u8>], schema: &SchemaRef, want: &[&str], over: f64) -> usize {
    let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
    let bound = Float64Array::new_scalar(over);
    let mut rows = 0;
    for block in blocks {
        rows += ColumnsView::serves(block, want).expect("a block that serves the columns");
        let view = ColumnsView::checked(block).expect("a block that reads");
        decoder.push_columns(&view).expect("columns for every field");
        let batch = decoder.finish().expect("a batch");
        let keep = gt(batch.column(0), &bound).expect("a comparison of doubles");
        black_box(filter_record_batch(&batch, &keep).expect("the rows kept"));
    }
    rows
}

/// Only what a scan asks of each block before it decodes it: whether it serves the columns, and its opening.
fn ask_blocks(blocks: &[Vec<u8>], want: &[&str]) -> usize {
    let mut rows = 0;
    for block in blocks {
        rows += ColumnsView::serves(block, want).expect("a block that serves the columns");
        black_box(ColumnsView::checked(block).expect("a block that reads").docs());
    }
    rows
}

fn main() {
    let rows: usize = std::env::args().nth(1).and_then(|arg| arg.parse().ok()).unwrap_or(2_000_000);
    println!("{rows} events of eight fields; the fastest of {PASSES} passes, one thread");
    let numbers_and_text = schema_of(&[("amount", DataType::Float64), ("country", DataType::Utf8)]);
    let two_numbers = schema_of(&[("user_id", DataType::Int64), ("amount", DataType::Float64)]);
    let typed = Pieces { typed: true, ..Pieces::NONE };
    for (each, pieces, how) in [
        (107, Pieces::NONE, "values as elements"),
        (1024, Pieces::NONE, "values as elements"),
        (8192, Pieces::NONE, "values as elements"),
        (65_536, Pieces::NONE, "values as elements"),
        (107, typed, "plain buffers"),
        (8192, typed, "plain buffers"),
    ] {
        let built = blocks(rows, each, pieces);
        let bytes: usize = built.iter().map(Vec::len).sum();
        println!(
            "-- {each} rows a block, {how}: {} blocks, {} bytes a row",
            built.len(),
            bytes / rows
        );
        let (nanos, read) = fastest(|| ask_blocks(&built, &["amount", "country"]));
        say("   asked and opened, nothing decoded", nanos, read);
        let (nanos, read) =
            fastest(|| read_blocks(&built, &numbers_and_text, &["amount", "country"]));
        say("   amount (a double) and country (a text)", nanos, read);
        let (nanos, read) = fastest(|| read_blocks(&built, &two_numbers, &["user_id", "amount"]));
        say("   user_id (an integer) and amount (a double)", nanos, read);
        // amount > 990 AND country = 'ES', asked of the cells: one row in twenty thousand passes.
        let mut filter = CellFilter::default();
        filter.push(&numbers_and_text, "amount", Operator::Gt, &ScalarValue::Float64(Some(990.0)));
        filter.push(
            &numbers_and_text,
            "country",
            Operator::Eq,
            &ScalarValue::Utf8(Some("ES".into())),
        );
        let mut passed = 0;
        let (nanos, read) = fastest(|| {
            let (rows, kept) =
                filter_blocks(&built, &numbers_and_text, &["amount", "country"], (&filter, 64));
            passed = kept;
            rows
        });
        say("   amount > 990 and country = 'ES' asked of the cells", nanos, read);
        println!("      {passed} rows of {read} became rows");
        // What of that is marking the documents each condition keeps, before any becomes a row.
        let mut number = CellFilter::default();
        number.push(&numbers_and_text, "amount", Operator::Gt, &ScalarValue::Float64(Some(990.0)));
        let want = ["amount", "country"];
        let (nanos, read) = fastest(|| mark_blocks(&built, &want, &number));
        say("      the marks of amount > 990 alone", nanos, read);
        let (nanos, read) = fastest(|| mark_blocks(&built, &want, &filter));
        say("      the marks of both conditions", nanos, read);
        let mut text = CellFilter::default();
        text.push(
            &numbers_and_text,
            "country",
            Operator::Eq,
            &ScalarValue::Utf8(Some("ES".into())),
        );
        let (nanos, read) = fastest(|| mark_blocks(&built, &want, &text));
        say("      the marks of country = 'ES' alone", nanos, read);
        // How many rows a filter keeps decides the cheaper way: only the rows kept, each value read at its place,
        // or the whole block to its arrays and the plan's filter over them. An amount is below 1,000.
        for share in [2, 4, 8, 16, 64] {
            let over = 1_000.0 - 1_000.0 / f64::from(share);
            let mut one = CellFilter::default();
            one.push(&numbers_and_text, "amount", Operator::Gt, &ScalarValue::Float64(Some(over)));
            let want = ["amount", "country"];
            let (kept, read) =
                fastest(|| filter_blocks(&built, &numbers_and_text, &want, (&one, 1)).0);
            let (whole, _) =
                fastest(|| whole_then_filtered(&built, &numbers_and_text, &want, over));
            let (kept, whole) = (kept / read as f64, whole / read as f64);
            println!(
                "      one row in {share:2} kept: only those rows {kept:6.2}, the whole block and its filter \
                 {whole:6.2} ns a row"
            );
        }
    }
    // The same values as plain buffers, a column after another: what a stretch of them costs to hand over.
    let amounts: Vec<f64> = (0..rows as u64).map(amount).collect();
    let users: Vec<i64> = (0..rows as u64).map(user).collect();
    let countries: Vec<String> = (0..rows as u64).map(country).collect();
    let mut text = Vec::with_capacity(rows * 2);
    let mut ends = Vec::with_capacity(rows + 1);
    ends.push(0_i32);
    for code in &countries {
        text.extend_from_slice(code.as_bytes());
        ends.push(text.len() as i32);
    }
    println!("-- plain buffers, {STRETCH_ROWS} rows a stretch");
    let (nanos, read) = fastest(|| {
        let mut read = 0;
        for from in (0..rows).step_by(STRETCH_ROWS) {
            let to = (from + STRETCH_ROWS).min(rows);
            let amount = Float64Array::new(ScalarBuffer::from(amounts[from..to].to_vec()), None);
            let user = Int64Array::new(ScalarBuffer::from(users[from..to].to_vec()), None);
            read += black_box(amount).len();
            black_box(user);
        }
        read
    });
    say("   user_id and amount, each stretch copied", nanos, read);
    let (nanos, read) = fastest(|| {
        let mut read = 0;
        for from in (0..rows).step_by(STRETCH_ROWS) {
            let to = (from + STRETCH_ROWS).min(rows);
            let amount = Float64Array::new(ScalarBuffer::from(amounts[from..to].to_vec()), None);
            let first = ends[from];
            let offsets: Vec<i32> = ends[from..=to].iter().map(|end| end - first).collect();
            let bytes = text[first as usize..ends[to] as usize].to_vec();
            let country = StringArray::new(
                OffsetBuffer::new(ScalarBuffer::from(offsets)),
                Buffer::from_vec(bytes),
                None,
            );
            read += black_box(amount).len();
            black_box(country);
        }
        read
    });
    say("   amount and country, each stretch copied", nanos, read);
    // What comparing a plain buffer of doubles with a value takes, a bit a row and the rows kept counted.
    let (nanos, read) = fastest(|| {
        let mut kept = 0;
        for from in (0..rows).step_by(BATCH_ROWS) {
            let stretch = &amounts[from..(from + BATCH_ROWS).min(rows)];
            let marks = BooleanBuffer::collect_bool(stretch.len(), |row| stretch[row] > 990.0);
            kept += black_box(marks).count_set_bits();
        }
        black_box(kept);
        rows
    });
    say("   amount > 990 as a bit a row, 8,192 rows at a time", nanos, read);
    let (nanos, read) = fastest(|| {
        let mut kept = 0_usize;
        for (row, amount) in amounts.iter().enumerate() {
            let code = &text[ends[row] as usize..ends[row + 1] as usize];
            kept += usize::from(*amount > 990.0 && code == b"ES");
        }
        black_box(kept);
        rows
    });
    say("   amount > 990 and country = 'ES' over the buffers", nanos, read);
}
