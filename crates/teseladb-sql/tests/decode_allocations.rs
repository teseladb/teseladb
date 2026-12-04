//! Allocations of the decoder of column blocks (025 FR-058). A scan decodes a block of a hundred documents for
//! every hundred rows it reads, so what a block costs beyond the values it gives is paid ninety thousand times over
//! a table of ten million rows. Each block allocated the names of its columns' paths again, a list of which rows
//! gave a value for each column, and kept each number as an optional value that was copied once more into its array
//! when the batch was made: `push_cells` 18.8 % and `BatchDecoder::finish` 7.6 % of the node's CPU in a projection of
//! ten million rows (025 campaign, profiled pass t2-all).

// The counting allocator wraps the system's, as in the storage's `scan_allocations.rs`.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{
    Array, Float64Array, Int64Array, StringArray, TimestampMillisecondArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView};
use teseladb_sql::source::BatchDecoder;

/// Counts the allocations of the thread that asks for them.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call goes to the system allocator unchanged; the count is a thread-local cell that allocates
// nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

const DOCS: i64 = 100;

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("total", DataType::Int64, true),
        Field::new("price", DataType::Float64, true),
        Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())), true),
        Field::new("country", DataType::Utf8, true),
    ]))
}

/// The column block of the documents `from..from + DOCS`, every one with its four values.
fn block(from: i64) -> Vec<u8> {
    let mut builder = ColumnsBuilder::default();
    for n in from..from + DOCS {
        let document = Document::new()
            .with("_id", Value::ObjectId([n as u8; 12]))
            .with("total", n)
            .with("price", n as f64 / 2.0)
            .with("at", Value::DateTime(1_700_000_000_000 + n))
            .with("country", if n % 2 == 0 { "ES" } else { "FR" });
        let bytes = document.to_bytes().expect("a document");
        builder.add(RawDoc::from_bytes(&bytes).expect("a document that reads"));
    }
    builder.finish().expect("a column block")
}

#[test]
fn decoding_a_block_allocates_for_its_values_alone() {
    let blocks: Vec<Vec<u8>> = (0..400).map(|block_number| block(block_number * DOCS)).collect();
    let views: Vec<ColumnsView<'_>> =
        blocks.iter().map(|b| ColumnsView::checked(b).expect("a block that reads")).collect();
    // The allocations of decoding the first `count` blocks into one batch, and the batch.
    let decode = |count: usize| {
        let mut decoder = BatchDecoder::new(schema(), None);
        let before = allocations();
        for view in &views[..count] {
            decoder.push_columns(view).expect("columns for every field");
        }
        let batch = decoder.finish().expect("a batch");
        (allocations() - before, batch)
    };
    let (of_half, _) = decode(200);
    let (of_all, batch) = decode(400);
    // Twice the blocks grow the buffers of the four columns once or twice more each: nothing for each block.
    assert!(
        of_all <= of_half + 24,
        "{of_all} allocations for 400 blocks, {of_half} for 200: {} for each block more",
        (of_all - of_half) / 200
    );
    // And the values are those of the documents.
    let rows = (400 * DOCS) as usize;
    assert_eq!(batch.num_rows(), rows);
    let total = batch.column(0).as_any().downcast_ref::<Int64Array>().expect("total");
    let price = batch.column(1).as_any().downcast_ref::<Float64Array>().expect("price");
    let at = batch.column(2).as_any().downcast_ref::<TimestampMillisecondArray>().expect("at");
    let country = batch.column(3).as_any().downcast_ref::<StringArray>().expect("country");
    assert_eq!((total.null_count(), price.null_count(), at.null_count()), (0, 0, 0));
    for row in [0, 1, 99, 100, rows - 1] {
        let n = row as i64;
        assert_eq!(total.value(row), n);
        assert_eq!(price.value(row), n as f64 / 2.0);
        assert_eq!(at.value(row), 1_700_000_000_000 + n);
        assert_eq!(country.value(row), if n % 2 == 0 { "ES" } else { "FR" });
    }
}

/// The buffers of a batch start with the room the batch before it took, and grow no more while it takes as much.
/// A scan gives batches of the same documents one after another, and each grew the buffers of its columns from
/// nothing, a copy of what they held at every doubling: 3 % of the CPU of an aggregation over ten million rows
/// (025 campaign, profiled pass `g9-all`).
#[test]
fn the_batch_after_another_starts_with_the_room_it_took() {
    let blocks: Vec<Vec<u8>> = (0..80).map(|block_number| block(block_number * DOCS)).collect();
    let views: Vec<ColumnsView<'_>> =
        blocks.iter().map(|b| ColumnsView::checked(b).expect("a block that reads")).collect();
    let mut decoder = BatchDecoder::new(schema(), None);
    let mut decode = || {
        let before = allocations();
        for view in &views {
            decoder.push_columns(view).expect("columns for every field");
        }
        let batch = decoder.finish().expect("a batch");
        (allocations() - before, batch)
    };
    let (of_first, first) = decode();
    let (of_second, second) = decode();
    assert_eq!(first, second);
    // The first batch doubles the buffers of its four columns a dozen times each; the second asks for them once.
    assert!(
        of_second * 2 <= of_first,
        "{of_second} allocations for the second batch of 8,000 rows, {of_first} for the first"
    );
}
