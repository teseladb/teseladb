//! Data types read from their names (025 T043, T212): every malformed name is refused with what was expected and
//! the token found in its place, quoted names keep their escaped quotes, and the old and new forms of a time zone
//! read the same — as the original's parser of type names reads them.

use std::str::FromStr;

use teseladb_columns::datatypes::{DataType, TimeUnit};

fn refused(name: &str) -> String {
    match DataType::from_str(name) {
        Ok(t) => panic!("{name} was read as {t}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_token_out_of_place_is_named_in_the_error() {
    // After `Interval(` only an interval unit may come: every other token is named as the parser names it.
    let tokens = [
        ("List", "List"),
        ("ListView", "ListView"),
        ("LargeList", "LargeList"),
        ("LargeListView", "LargeListView"),
        ("FixedSizeList", "FixedSizeList"),
        ("Timestamp", "Timestamp"),
        ("Time32", "Time32"),
        ("Time64", "Time64"),
        ("Duration", "Duration"),
        ("Interval", "Interval"),
        ("ms", "TimeUnit(Millisecond)"),
        ("(", "("),
        (")", ")"),
        (",", ","),
        (":", ":"),
        ("Some", "Some"),
        ("None", "None"),
        ("FixedSizeBinary", "FixedSizeBinary"),
        ("Decimal32", "Decimal32"),
        ("Decimal64", "Decimal64"),
        ("Decimal128", "Decimal128"),
        ("Decimal256", "Decimal256"),
        ("Dictionary", "Dictionary"),
        ("7", "Integer(7)"),
        ("\"name\"", "DoubleQuotedString(name)"),
        ("'name'", "SingleQuotedString(name)"),
        ("Struct", "Struct"),
        ("Union", "Union"),
        ("Dense", "Dense"),
        ("Map", "Map"),
        ("sorted", "sorted"),
        ("unsorted", "unsorted"),
        ("RunEndEncoded", "RunEndEncoded"),
        ("non-null", "non-null"),
        ("nullable", "nullable"),
        ("field", "field"),
        ("x", "x"),
        ("Int16", "Int16"),
    ];
    for (token, shown) in tokens {
        let message = refused(&format!("Interval({token})"));
        assert!(
            message.contains(&format!("finding IntervalUnit for Interval, got {shown}")),
            "{token}: {message}"
        );
    }
}

#[test]
fn malformed_names_are_refused_with_what_was_expected() {
    let cases = [
        (
            "FixedSizeList(5 Int32)",
            "Expected 'x' or ',' after length for FixedSizeList, got 'Int32'",
        ),
        ("FixedSizeList(-1, Int32)", "FixedSizeList length must be non-negative"),
        ("FixedSizeBinary(-1)", "FixedSizeBinary length must be non-negative"),
        ("Timestamp(5)", "finding TimeUnit for Timestamp, got Integer(5)"),
        ("Timestamp(ns, 5)", "Expected None, Some, or a timezone string"),
        ("Timestamp(ns 5)", "Expected comma followed by a timezone, or an ), got"),
        ("Timestamp(ns, Some(5))", "expected double quoted string for Timezone, got 'Integer(5)'"),
        ("Time32(ns)", "Time32 time unit must be 's' or 'ms'"),
        ("Time64(s)", "Time64 time unit must be 'µs' or 'ns'"),
        ("Decimal32(0, 0)", "Decimal32 precision must be in range [1, 9]"),
        ("Decimal128(5, 9)", "Decimal128 scale '9' cannot be greater than precision '5'"),
        ("Decimal64(300, 0)", "converting 300 into u8"),
        ("Decimal256(10, 300)", "converting 300 into i8"),
        ("FixedSizeBinary(99999999999)", "converting 99999999999 into i32"),
        ("FixedSizeBinary(123456789012345678901234567890)", "as integer"),
        (
            "Struct(\"a\": Int32 \"b\": Int32)",
            "Expected ',' or ')', but got 'DoubleQuotedString(b)'",
        ),
        ("Union(5)", "finding UnionMode for Union, got Integer(5)"),
        (
            "Map(\"entries\": non-null Int32, sorted)",
            "Map entries must be a Struct type, got Int32",
        ),
        (
            "Map(\"entries\": non-null Struct(\"k\": non-null Utf8, \"v\": Int32, \"w\": Int32), sorted)",
            "Map entries must contain two children, got 3",
        ),
        (
            "Map(\"entries\": non-null Struct(\"k\": non-null Utf8, \"v\": Int32), 5)",
            "Expected sorted or unsorted for a map; got Integer(5)",
        ),
        ("Struct(\"abc: Int32)", "Unterminated string at"),
        ("Struct(\"\": Int32)", "empty strings aren't allowed"),
        ("Gibberish", "unknown token: Gibberish"),
    ];
    for (name, reason) in cases {
        let message = refused(name);
        assert!(message.contains(reason), "{name}: {message}");
    }
}

#[test]
fn time_zones_and_quoted_names_read_in_every_form() {
    let zone = Some("+01:00".into());
    for name in ["Timestamp(ms, \"+01:00\")", "Timestamp(Millisecond, Some(\"+01:00\"))"] {
        assert_eq!(
            DataType::from_str(name).expect("a timestamp"),
            DataType::Timestamp(TimeUnit::Millisecond, zone.clone())
        );
    }
    for name in ["Timestamp(us)", "Timestamp(Microsecond, None)", "Timestamp(µs)"] {
        assert_eq!(
            DataType::from_str(name).expect("a timestamp"),
            DataType::Timestamp(TimeUnit::Microsecond, None)
        );
    }
    // An escaped quote stays in the name with its backslash.
    let DataType::Struct(fields) =
        DataType::from_str("Struct(\"a\\\"b\": Int32)").expect("a struct")
    else {
        panic!("not a struct")
    };
    assert_eq!(fields[0].name(), "a\\\"b");
    // Each type reads back from its own name.
    for t in [
        DataType::FixedSizeList(
            std::rc::Rc::new(teseladb_columns::datatypes::Field::new_list_field(
                DataType::Int8,
                true,
            )),
            4,
        ),
        DataType::Interval(teseladb_columns::datatypes::IntervalUnit::DayTime),
        DataType::Duration(TimeUnit::Nanosecond),
        DataType::Dictionary(Box::new(DataType::Int16), Box::new(DataType::LargeUtf8)),
        DataType::Decimal32(9, 2),
    ] {
        assert_eq!(DataType::from_str(&t.to_string()).expect("read back"), t);
    }
}
