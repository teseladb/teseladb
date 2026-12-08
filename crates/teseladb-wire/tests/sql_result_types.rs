//! The BSON value of each type of a statement's result (`contracts/sql-command.md`, types of the result): the small
//! and unsigned integers as longs, the timestamps of every unit and the dates as dates, the intervals as documents of
//! months, days and nanoseconds, and the binaries as binData.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_names::SQL_FN_CAST_BY_TYPE_NAME;

/// `SELECT` of each `(value, type, alias)`: the value cast to the column type the type names.
fn casts(columns: &[(&str, &str, &str)]) -> String {
    let list: Vec<String> = columns
        .iter()
        .map(|(v, t, alias)| format!("{SQL_FN_CAST_BY_TYPE_NAME}({v}, '{t}') AS {alias}"))
        .collect();
    format!("SELECT {}", list.join(", "))
}

fn row(select: &str) -> Document {
    let mut m = Mem::new();
    let r = m.run("shop", doc(&[("sql", Value::from(select))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{select}: {r:?}");
    match field(&r, "cursor.firstBatch") {
        Value::Array(rows) => match rows.first() {
            Some(Value::Document(d)) => d.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn interval(months: i64, days: i64, nanos: i64) -> Value {
    Value::Document(Document::new().with("months", months).with("days", days).with("nanos", nanos))
}

#[test]
fn small_and_unsigned_integers_go_as_longs() {
    let d = row(&casts(&[
        ("-1", "Int8", "i8"),
        ("-2", "Int16", "i16"),
        ("3", "UInt8", "u8"),
        ("4", "UInt16", "u16"),
        ("5", "UInt32", "u32"),
        ("6", "UInt64", "u64"),
    ]));
    let got: Vec<&Value> =
        ["i8", "i16", "u8", "u16", "u32", "u64"].iter().map(|k| field(&d, k)).collect();
    let want: Vec<Value> = [-1, -2, 3, 4, 5, 6].iter().map(|n| Value::Int64(*n)).collect();
    assert_eq!(got, want.iter().collect::<Vec<_>>());
}

#[test]
fn timestamps_of_every_unit_and_dates_go_as_dates() {
    let long = format!("{SQL_FN_CAST_BY_TYPE_NAME}(86400000, 'Int64')");
    let d = row(&casts(&[
        ("2", "Timestamp(Second, None)", "s"),
        ("2000", "Timestamp(Millisecond, None)", "ms"),
        ("2000999", "Timestamp(Microsecond, None)", "us"),
        ("2000999999", "Timestamp(Nanosecond, None)", "ns"),
        (long.as_str(), "Date64", "d64"),
        ("1", "Date32", "d32"),
    ]));
    for k in ["s", "ms", "us", "ns"] {
        assert_eq!(field(&d, k), &Value::DateTime(2000), "{k}");
    }
    assert_eq!(field(&d, "d64"), &Value::DateTime(86_400_000));
    assert_eq!(field(&d, "d32"), &Value::DateTime(86_400_000));
}

#[test]
fn intervals_go_as_months_days_and_nanoseconds() {
    // An interval of the statement is of months, days and nanoseconds (no cast reaches the other two layouts).
    let d = row("SELECT INTERVAL '1 month 2 days 3 nanoseconds' AS mdn");
    assert_eq!(field(&d, "mdn"), &interval(1, 2, 3));
}

#[test]
fn binaries_go_as_bin_data() {
    let d = row(&casts(&[
        ("X'0102'", "Binary", "b"),
        ("X'0304'", "LargeBinary", "lb"),
        ("X'0506'", "FixedSizeBinary(2)", "fb"),
    ]));
    let bin = |bytes: &[u8]| Value::Binary { subtype: 0, bytes: bytes.to_vec() };
    assert_eq!(field(&d, "b"), &bin(&[1, 2]));
    assert_eq!(field(&d, "lb"), &bin(&[3, 4]));
    assert_eq!(field(&d, "fb"), &bin(&[5, 6]));
}
