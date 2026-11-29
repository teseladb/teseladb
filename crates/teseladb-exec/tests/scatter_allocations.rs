//! What the program of a split aggregation takes from the allocator for each stored document
//! (010 FR-027): a program that reads some top-level fields and nothing else makes of each
//! document its filter keeps those fields alone, not a copy of the document and every field of
//! it.

// The counting allocator wraps the system's, as in `group_allocations.rs`.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use teseladb_bson::{Document, RawDoc, RawValue};
use teseladb_exec::expr::Ctx;
use teseladb_exec::pipeline::Pipeline;

/// Counts the bytes the thread that asks for them takes.
struct Counting;

thread_local! {
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call goes to the system allocator unchanged; the count is a thread-local cell
// that allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        BYTES.with(|c| c.set(c.get() + layout.size() as u64));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        BYTES.with(|c| c.set(c.get() + size as u64));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn taken() -> u64 {
    BYTES.with(Cell::get)
}

fn parse(stages: &[Document]) -> Pipeline {
    let bytes: Vec<Vec<u8>> = stages.iter().map(|s| s.to_bytes().expect("small")).collect();
    let values: Vec<RawValue<'_>> = bytes
        .iter()
        .map(|b| RawValue::Document(RawDoc::from_bytes(b).expect("a document")))
        .collect();
    Pipeline::parse(&values, &Ctx::checked(std::iter::empty())).expect("a pipeline")
}

/// A document as the one-node load's: two fields an aggregation reads among 1,700 bytes it
/// does not.
fn wide(i: i32) -> Document {
    Document::new()
        .with("_id", i)
        .with("g", i % 4)
        .with("pad", "x".repeat(1600))
        .with("c", i % 7)
        .with("tail", "y".repeat(60))
}

/// Rows of the load's shape, a quarter of which the `$match` below keeps.
const ROWS: i32 = 256;
const KEPT: u64 = 64;

#[test]
fn a_program_that_reads_two_fields_makes_only_them_of_each_document() {
    let rows: Vec<(Vec<u8>, Vec<u8>)> =
        (0..ROWS).map(|i| (Vec::new(), wide(i).to_bytes().expect("small"))).collect();
    let count = Document::new().with("$sum", 1);
    let stages = vec![
        Document::new().with("$match", Document::new().with("g", 1)),
        Document::new().with("$group", Document::new().with("_id", "$c").with("n", count)),
    ];
    let pipeline = parse(&stages);
    let split = pipeline.scatter(&stages, false, 100 << 20).expect("the pipeline splits");
    let program = split.program();
    assert_eq!(program.columns(), Some(vec!["c".to_owned(), "g".to_owned()]), "what it reads");
    // Once before the count: what the first run sets up is not of the documents.
    assert!(program.run(&rows).is_some(), "the program runs");
    let before = taken();
    let groups = program.run(&rows);
    let bytes = taken() - before;
    assert!(groups.is_some(), "the program runs");
    let each = bytes / u64::from(ROWS.unsigned_abs());
    println!("{bytes} bytes for {ROWS} rows, {KEPT} of them kept: {each} a row");
    // What is left is of each row the filter reads, kept or not. With every kept document
    // copied and all its fields read, the run took 494,863 bytes: 1,933 a row.
    assert!(each < 600, "{bytes} bytes for {ROWS} rows: {each} a row");
}
