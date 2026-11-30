//! The filter a statement sends to the stored bytes for a double column keeps every row SQL keeps (025 FR-030): a
//! differential test of the stored filter, as a scan evaluates it, against SQL's comparison of the values the scan
//! decodes, over the hard values of doubles: NaN of both signs, both zeros, both infinities, integers around 2^53,
//! decimals of every kind and the neighbours of each literal.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, Float64Array};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::{BatchDecoder, CollectionSource, TableKind, scan_request};
use teseladb_sqlplan::expr::{Expr, TableSource, col, lit};

use super::super::query::StoredFilter;

const TWO_53: i64 = 1 << 53;

fn decimal(text: &str) -> Value {
    Value::Decimal128(text.parse().expect("a decimal"))
}

/// The values the column holds, of each type a double column reads.
fn values() -> Vec<Value> {
    let negative_nan = f64::from_bits(f64::NAN.to_bits() | (1 << 63));
    let doubles = [
        f64::NAN,
        negative_nan,
        0.0,
        -0.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1.5,
        -1.5,
        5.0,
        5.0_f64.next_up(),
        5.0_f64.next_down(),
        TWO_53 as f64,
        f64::MAX,
        f64::MIN,
        f64::from_bits(1),
        -f64::from_bits(1),
        1e300,
    ];
    let mut values: Vec<Value> = doubles.into_iter().map(Value::Double).collect();
    for n in [
        TWO_53 - 1,
        TWO_53,
        TWO_53 + 1,
        TWO_53 + 2,
        TWO_53 + 3,
        -(TWO_53 + 1),
        i64::MAX,
        i64::MIN,
        0,
        5,
        -1,
    ] {
        values.push(Value::Int64(n));
    }
    values.extend([Value::Int32(5), Value::Int32(-1), Value::Int32(0)]);
    for text in [
        "1.5",
        "-0",
        "0",
        "NaN",
        "Infinity",
        "-Infinity",
        "1E+400",
        "-1E+400",
        "9007199254740993",
        "5.0000000000000000000000001",
        "4.9999999999999999999999999",
        "1E-400",
        "-1E-400",
    ] {
        values.push(decimal(text));
    }
    values
}

/// The literals a statement compares the column with.
fn literals() -> Vec<f64> {
    let mut literals = vec![
        0.0,
        -0.0,
        5.0,
        -1.5,
        1.5,
        TWO_53 as f64,
        (TWO_53 + 2) as f64,
        f64::MAX,
        f64::MIN,
        f64::from_bits(1),
        -f64::from_bits(1),
        5.0_f64.next_up(),
        5.0_f64.next_down(),
        1e300,
        -1.0,
        9.223_372_036_854_776e18,
    ];
    // Not finite: not sent, still checked.
    literals.extend([f64::NAN, f64::INFINITY, f64::NEG_INFINITY]);
    literals
}

/// What SQL does with `x op v` on a double `x` (a NULL keeps nothing): the total order of doubles.
fn sql_keeps(x: Option<f64>, op: &str, v: f64) -> bool {
    let Some(x) = x else { return false };
    let order = x.total_cmp(&v);
    match op {
        "=" => order.is_eq(),
        "<>" => order.is_ne(),
        "<" => order.is_lt(),
        "<=" => order.is_le(),
        ">" => order.is_gt(),
        ">=" => order.is_ge(),
        _ => unreachable!("an operator of the test"),
    }
}

fn filter_of(op: &str, v: f64) -> Expr {
    let x = col("x");
    match op {
        "=" => x.eq(lit(v)),
        "<>" => x.not_eq(lit(v)),
        "<" => x.lt(lit(v)),
        "<=" => x.lt_eq(lit(v)),
        ">" => x.gt(lit(v)),
        ">=" => x.gt_eq(lit(v)),
        _ => unreachable!("an operator of the test"),
    }
}

#[test]
fn the_filter_on_the_bytes_of_a_double_column_keeps_every_row_sql_keeps() {
    let schema = SqlSchema::new(vec![Field::new("x", DataType::Float64, true)], Source::Declared);
    let source = CollectionSource::new(
        TableName::new("shop", "doubles"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    );
    let table = source.schema();
    let x_at = table.index_of("x").expect("the column x");
    let docs: Vec<Vec<u8>> = values()
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            Document::new().with("_id", i as i64).with("x", value).to_bytes().expect("BSON")
        })
        .collect();
    // The doubles the scan gives SQL for each document.
    let mut decoder = BatchDecoder::new(table, Some(&[x_at]));
    for doc in &docs {
        decoder.push_row(doc).expect("a document");
    }
    let batch = decoder.finish().expect("a batch");
    let xs = batch.column(0).as_any().downcast_ref::<Float64Array>().expect("doubles");
    let xs: Vec<Option<f64>> =
        (0..xs.len()).map(|i| (!xs.is_null(i)).then(|| xs.value(i))).collect();

    let (mut sent, mut ruled_out) = (0, 0);
    for v in literals() {
        for op in ["=", "<>", "<", "<=", ">", ">="] {
            let filter = filter_of(op, v);
            let Some(prefilter) = scan_request(&source, None, &[filter], None).prefilter else {
                continue;
            };
            sent += 1;
            let stored = StoredFilter::new(&prefilter, b"", None).expect("a query filter");
            for (doc, x) in docs.iter().zip(&xs) {
                let mut fault = None;
                let kept = stored.keep(&[doc.as_slice()], &mut fault) & 1 == 1;
                assert!(fault.is_none(), "{fault:?}");
                if sql_keeps(*x, op, v) {
                    assert!(
                        kept,
                        "x {op} {v:e}: SQL keeps {x:?}, the bytes' filter {prefilter:?} rules it out"
                    );
                } else if !kept {
                    ruled_out += 1;
                }
            }
        }
    }
    assert!(sent > 50, "the filters of finite literals are sent: {sent}");
    assert!(ruled_out > 0, "the filter on the bytes still rules rows out");
}
