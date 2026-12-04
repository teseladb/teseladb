//! What the length of a text costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The function alone, as a projection asks it of the rows of a batch: ten million names of devices, from two
//! to seven letters, in batches of 8,192. Each text was made a string to ask for its length, though the bytes of
//! an ASCII text are those between where it starts and where the next one does: 16 % of the CPU of a statement
//! that takes the greatest length of a text of ten million rows (profiled pass `o9-all`).
//!
//! ```text
//! cargo run --release -p teseladb-sqlfn --example length_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{Array, ArrayRef, Int32Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlfn::scalar::unicode::character_length::CharacterLengthFunc;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

const ROWS: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;
const DEVICES: [&str; 5] = ["desktop", "mobile", "tablet", "tv", "watch"];

fn main() {
    let batches: Vec<ArrayRef> = (0..ROWS)
        .step_by(BATCH_ROWS)
        .map(|start| -> ArrayRef {
            let rows = start..(start + BATCH_ROWS).min(ROWS);
            Rc::new(StringArray::from_iter_values(
                rows.map(|row| DEVICES[(row * 7) % DEVICES.len()]),
            ))
        })
        .collect();
    let length = CharacterLengthFunc::new();
    let text = Rc::new(Field::new("device", DataType::Utf8, true));
    let lengths = Rc::new(Field::new("length", DataType::Int32, true));
    let config = Rc::new(ConfigOptions::default());
    let mut best = f64::MAX;
    let mut total = 0_i64;
    for _ in 0..5 {
        let start = Instant::now();
        total = 0;
        for batch in &batches {
            let args = ScalarFunctionArgs {
                args: vec![ColumnarValue::Array(Rc::clone(batch))],
                arg_fields: vec![Rc::clone(&text)],
                number_rows: batch.len(),
                return_field: Rc::clone(&lengths),
                config_options: Rc::clone(&config),
            };
            let out = length.invoke_with_args(args).expect("lengths").into_array(batch.len());
            let out = out.expect("a column of lengths");
            let out = out.as_any().downcast_ref::<Int32Array>().expect("lengths of 32 bits");
            total += out.values().iter().map(|length| i64::from(*length)).sum::<i64>();
        }
        best = best.min(start.elapsed().as_nanos() as f64 / ROWS as f64);
    }
    println!("the lengths of {ROWS} texts in batches of {BATCH_ROWS}, the fastest of five runs");
    println!(
        "   {best:6.2} ns a row   {:6.1} ms   {total} letters in all",
        best * ROWS as f64 / 1e6
    );
}
