//! What the repetitions of a subquery ask of the memory: work counted, not time.

// The counting allocator wraps that of the system, as in the tests of the other crates that count.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use crate::statements::Client;

/// Counts the allocations of the thread that asks for them.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    ALLOCATIONS.with(|c| c.set(c.get() + 1));
}

// SAFETY: every call goes to the allocator of the system unchanged; the count is a cell of the thread that allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the contract of the caller, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the contract of the caller, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        // SAFETY: the contract of the caller, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// How many rows the table of sales has, of how many products.
const ROWS: u64 = 2_000;
const PRODUCTS: u64 = 10;

/// The rows of the statement that repeats the subquery so many times, and the allocations it took.
fn counted(c: &mut Client, repetitions: u64) -> (String, u64) {
    let text = format!(
        "select count(*) from sales s where s.id <= {repetitions} and amount > \
         (select avg(t.amount) from sales t where t.product = s.product)"
    );
    // The first time reads the catalog.
    c.send(&text);
    let before = ALLOCATIONS.with(Cell::get);
    let answer = c.send(&text);
    (answer, ALLOCATIONS.with(Cell::get) - before)
}

fn sales() -> Client {
    let mut c = Client::new();
    let made = [
        "create table sales (id bigint primary key, customer int not null, product int not null, day date not null, \
         quantity int not null, amount numeric(12, 2) not null, discount float8 not null, note text not null)"
            .to_owned(),
        format!(
            "insert into sales select g, g % 100 + 1, (g % {PRODUCTS} + 1)::int, date '2020-01-01' + (g * 31 % 2190)::int, \
             (g % 50 + 1)::int, (g * 48271 % 1000000) / 100.0, (g % 11) / 100.0::float8, md5(g::text) \
             from generate_series(1, {ROWS}) g"
        ),
    ];
    for text in made {
        let answer = c.send(&text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    c
}

/// The allocations a repetition adds.
fn of_each(c: &mut Client) -> u64 {
    let (few, many) = (counted(c, 20), counted(c, 120));
    (many.1 - few.1) / 100
}

/// The most a repetition may ask for, whatever the rows of the table are.
const OF_A_REPETITION: u64 = 40;
/// The most the reading of a row may, with what the ranges in memory of these tests ask for to give it.
const OF_A_ROW: u64 = 9;
/// The most a repetition by columns may: its operators are made again each time.
const OF_A_REPETITION_BY_COLUMNS: u64 = 400;

/// Without an index on the product every repetition looks at the whole table. Its rows are read once and kept, and neither
/// looking at one nor adding it up asks for memory.
#[test]
fn a_repeated_subquery_does_not_ask_for_memory_for_every_row_it_looks_at() {
    let of_each = of_each(&mut sales());
    assert!(of_each <= OF_A_REPETITION, "{of_each} allocations for each repetition");
}

/// The rows of a table that does not fit in `work_mem` are read each time.
#[test]
fn a_row_read_again_asks_for_its_own_memory_alone() {
    let mut c = sales();
    c.send("set work_mem = '64kB'");
    let of_each = of_each(&mut c);
    assert!(of_each <= ROWS * OF_A_ROW, "{of_each} allocations for each {ROWS} rows");
}

/// A table large enough to be read by columns. The rows the condition takes go on by themselves, in the place of others.
#[test]
fn a_repetition_by_columns_does_not_either() {
    let mut c = sales();
    let more = c.send(
        "insert into sales select g, g % 100 + 1, (g % 10 + 1)::int, date '2020-01-01' + (g * 31 % 2190)::int, \
         (g % 50 + 1)::int, (g * 48271 % 1000000) / 100.0, (g % 11) / 100.0::float8, md5(g::text) \
         from generate_series(2001, 10000) g",
    );
    assert!(!more.contains("ERROR"), "{more}");
    let plan = c.send(
        "explain select count(*) from sales s where amount > (select avg(t.amount) from sales t \
         where t.product = s.product)",
    );
    assert!(plan.contains("Custom Scan (Columns)"), "{plan}");
    let of_each = of_each(&mut c);
    assert!(of_each <= OF_A_REPETITION_BY_COLUMNS, "{of_each} allocations for each repetition");
}
