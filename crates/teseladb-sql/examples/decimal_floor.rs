//! What reading a column of decimals costs, a value in nanoseconds (025 campaign, 0.3.0).
//!
//! Two million rows of a number and a price, a decimal of two places as the amounts of the TPC-H tables are,
//! read from their column blocks of 8,192 rows into the arrays of a batch, in one thread and without the node. A
//! decimal went to its array through its text: the text written from its bits and then read digit by digit. The
//! number beside it says what a column kept as a plain buffer costs.
//!
//!     cargo run --release -p teseladb-sql --example decimal_floor

use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use teseladb_bson::{Decimal128, Document, RawDoc, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_sql::source::BatchDecoder;

const ROWS: usize = 2_000_000;
const BLOCK_ROWS: usize = 8192;
const PASSES: usize = 5;

/// The column blocks of the rows, each a number and a price of two decimal places.
fn blocks() -> Vec<Vec<u8>> {
    let pieces = Pieces { typed: true, ..Pieces::NONE };
    let mut out = Vec::with_capacity(ROWS / BLOCK_ROWS + 1);
    let mut builder = ColumnsBuilder::with_pieces(pieces);
    for n in 0..ROWS {
        let cents = (n as u128 * 7_919) % 10_000_000;
        let price = Decimal128::from_parts(false, cents, -2).expect("a price");
        let bytes = Document::new()
            .with("n", n as i64)
            .with("price", Value::Decimal128(price))
            .to_bytes()
            .expect("a document");
        builder.add(RawDoc::from_bytes(&bytes).expect("a document that reads"));
        if (n + 1) % BLOCK_ROWS == 0 || n + 1 == ROWS {
            let full = std::mem::replace(&mut builder, ColumnsBuilder::with_pieces(pieces));
            out.push(full.finish().expect("a column block"));
        }
    }
    out
}

/// Reads the column of `schema` from `blocks` into batches, and says what a value took in the fastest pass.
fn measure(name: &str, blocks: &[Vec<u8>], schema: &SchemaRef) {
    let mut best = f64::MAX;
    for _ in 0..PASSES {
        let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
        let started = Instant::now();
        let mut rows = 0;
        for block in blocks {
            let view = ColumnsView::checked(block).expect("a block that reads");
            decoder.push_columns(&view).expect("the column of the field");
            rows += black_box(decoder.finish().expect("a batch")).num_rows();
        }
        assert_eq!(rows, ROWS);
        best = best.min(started.elapsed().as_nanos() as f64 / ROWS as f64);
    }
    println!("   {name:<34} {best:7.2} ns a value   {:7.1} ms for ten million", best * 10.0);
}

fn main() {
    let blocks = blocks();
    let column = |name: &str, kind: DataType| -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new(name, kind, true)]))
    };
    println!(
        "{ROWS} rows in column blocks of {BLOCK_ROWS}; the fastest of {PASSES} passes, one thread"
    );
    measure("n (an integer of 64 bits)", &blocks, &column("n", DataType::Int64));
    measure(
        "price (a decimal of two places)",
        &blocks,
        &column("price", DataType::Decimal128(15, 2)),
    );
}
