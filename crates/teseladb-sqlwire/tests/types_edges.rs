//! The forms of the protocol's types at their edges (025 FR-041, FR-069): every list type, years before Christ and
//! zones of half hours, `numeric` in binary with its weights and its damaged forms, and every spelling of a
//! parameter the node takes or refuses.

use teseladb_sqlwire::types::{
    ColumnType, Context, FORMAT_BINARY, FORMAT_TEXT, Value, days_from_civil, oid, parse_decimal,
    parse_param, parse_timestamp, to_binary, to_text,
};

const UTC: Context = Context { offset_seconds: 0 };
/// 2026-01-01 00:00:00 UTC in microseconds since 1970.
const NEW_YEAR_2026: i64 = 1_767_225_600_000_000;

fn list(item: ColumnType) -> ColumnType {
    ColumnType::List(Box::new(item))
}

fn text_param(text: &str, type_oid: u32) -> Result<Value, &'static str> {
    parse_param(Some(text.as_bytes()), type_oid, FORMAT_TEXT, UTC).map_err(|e| e.code)
}

fn binary_param(bytes: &[u8], type_oid: u32) -> Result<Value, &'static str> {
    parse_param(Some(bytes), type_oid, FORMAT_BINARY, UTC).map_err(|e| e.code)
}

#[test]
fn each_list_type_is_announced_as_the_array_of_its_items() {
    let cases = [
        (list(ColumnType::Boolean), oid::BOOL_ARRAY),
        (list(ColumnType::Float64), oid::FLOAT8_ARRAY),
        (list(ColumnType::Decimal { scale: 2 }), oid::NUMERIC_ARRAY),
        (list(ColumnType::ObjectId), oid::TEXT_ARRAY),
        (list(ColumnType::Timestamp), oid::TIMESTAMPTZ_ARRAY),
        (list(ColumnType::Date), oid::DATE_ARRAY),
        (list(ColumnType::Binary), oid::BYTEA_ARRAY),
        (list(list(ColumnType::Int64)), oid::JSONB),
    ];
    for (ty, expected) in cases {
        assert_eq!((ty.oid(), ty.size()), (expected, -1), "{ty:?}");
    }
}

#[test]
fn instants_before_christ_and_zones_of_half_hours_are_written_as_the_tools_read_them() {
    // The last day of the year 1 before Christ, at one in the morning.
    let micros = -719_163 * 86_400_000_000 + 3_600_000_000;
    assert_eq!(
        to_text(&Value::Timestamp(micros), &ColumnType::Timestamp, UTC).as_deref(),
        Some("0001-12-31 01:00:00+00 BC")
    );
    let kolkata = Context { offset_seconds: 5 * 3600 + 1800 };
    assert_eq!(
        to_text(&Value::Timestamp(NEW_YEAR_2026), &ColumnType::Timestamp, kolkata).as_deref(),
        Some("2026-01-01 05:30:00+05:30")
    );
    assert_eq!(
        to_text(&Value::Float64(f64::INFINITY), &ColumnType::Float64, UTC).as_deref(),
        Some("Infinity")
    );
}

#[test]
fn a_list_in_a_column_that_is_not_a_list_is_written_as_a_list_of_text() {
    let items = Value::List(vec![Value::Int64(1), Value::Utf8("a b".into())]);
    assert_eq!(to_text(&items, &ColumnType::Utf8, UTC).as_deref(), Some("{1,\"a b\"}"));
    let binary = to_binary(&Value::List(vec![Value::Utf8("a".into())]), &ColumnType::Utf8, UTC);
    let mut expected = Vec::new();
    for word in [1i32, 0, 25, 1, 1, 1] {
        expected.extend_from_slice(&word.to_be_bytes());
    }
    expected.push(b'a');
    assert_eq!(binary, Some(expected));
}

#[test]
fn every_other_value_is_written_in_binary_as_its_type_says() {
    let b = |v: Value, ty: ColumnType| to_binary(&v, &ty, UTC);
    assert_eq!(b(Value::Null, ColumnType::Int64), None);
    assert_eq!(b(Value::Bool(false), ColumnType::Boolean), Some(vec![0]));
    assert_eq!(b(Value::Utf8("ñ".into()), ColumnType::Utf8), Some("ñ".as_bytes().to_vec()));
    assert_eq!(b(Value::Binary(vec![9, 8]), ColumnType::Binary), Some(vec![9, 8]));
    assert_eq!(
        b(Value::ObjectId([0xab; 12]), ColumnType::ObjectId),
        Some(b"abababababababababababab".to_vec())
    );
    let mut empty = Vec::new();
    for word in [0i32, 0, 20] {
        empty.extend_from_slice(&word.to_be_bytes());
    }
    assert_eq!(b(Value::List(vec![]), list(ColumnType::Int64)), Some(empty));
    // A list of documents travels as one jsonb.
    let documents = b(Value::List(vec![Value::Json("{}".into())]), list(ColumnType::Struct));
    let mut expected = vec![1];
    expected.extend_from_slice(b"{\"{}\"}");
    assert_eq!(documents, Some(expected));
}

#[test]
fn numeric_in_binary_drops_its_zero_groups_and_keeps_its_sign() {
    let numeric = |unscaled, scale| {
        to_binary(&Value::Decimal { unscaled, scale }, &ColumnType::Decimal { scale }, UTC).unwrap()
    };
    // 0.0005: one digit, 5, at weight -1.
    assert_eq!(numeric(5, 4), [0, 1, 0xff, 0xff, 0, 0, 0, 4, 0, 5]);
    // -1.5: digits 1 and 5000, weight 0, negative.
    assert_eq!(numeric(-15, 1), [0, 2, 0, 0, 0x40, 0, 0, 1, 0, 1, 0x13, 0x88]);
    for (unscaled, scale) in [(5, 4), (-15, 1)] {
        assert_eq!(
            binary_param(&numeric(unscaled, scale), oid::NUMERIC),
            Ok(Value::Decimal { unscaled, scale })
        );
    }
}

#[test]
fn a_binary_numeric_with_more_digits_than_its_scale_is_cut_to_it() {
    // 0.12345 sent with scale 2: digits 1234 and 5000 at weight -1.
    let bytes = [0, 2, 0xff, 0xff, 0, 0, 0, 2, 0x04, 0xd2, 0x13, 0x88];
    assert_eq!(binary_param(&bytes, oid::NUMERIC), Ok(Value::Decimal { unscaled: 12, scale: 2 }));
}

#[test]
fn a_damaged_binary_numeric_is_refused() {
    let mut too_large = vec![0, 11, 0, 10, 0, 0, 0, 0];
    for _ in 0..11 {
        too_large.extend_from_slice(&[0x27, 0x0f]);
    }
    let cases: [&[u8]; 8] = [
        &[0, 1],
        &[0xff, 0xff, 0, 0, 0, 0, 0, 0],
        &[0, 0, 0, 0, 0, 0, 0xff, 0xff],
        &[0, 0, 0, 0, 0x12, 0x34, 0, 0],
        &[0, 1, 0, 0, 0, 0, 0, 0],
        &[0, 1, 0, 0, 0, 0, 0, 0, 0x27, 0x10],
        &[0, 1, 0, 20, 0, 0, 0, 0, 0, 1],
        &too_large,
    ];
    for bytes in cases {
        assert_eq!(binary_param(bytes, oid::NUMERIC), Err("22023"), "{bytes:?}");
    }
}

#[test]
fn every_binary_parameter_type_is_read() {
    assert_eq!(binary_param(&[0], oid::BOOL), Ok(Value::Bool(false)));
    assert_eq!(binary_param(&1.5f32.to_bits().to_be_bytes(), oid::FLOAT4), Ok(Value::Float64(1.5)));
    assert_eq!(binary_param(&1i32.to_be_bytes(), oid::DATE), Ok(Value::Date(10_958)));
    assert_eq!(
        binary_param(&0i64.to_be_bytes(), oid::TIMESTAMP),
        Ok(Value::Timestamp(946_684_800_000_000))
    );
    assert_eq!(binary_param(&[1, 2], oid::BYTEA), Ok(Value::Binary(vec![1, 2])));
    assert_eq!(binary_param(b"[1]", oid::JSON), Ok(Value::Json("[1]".into())));
    assert_eq!(binary_param(b"v", oid::VARCHAR), Ok(Value::Utf8("v".into())));
    assert_eq!(binary_param(b"u", oid::UNSPECIFIED), Ok(Value::Utf8("u".into())));
}

#[test]
fn a_binary_parameter_that_does_not_read_as_its_type_is_refused() {
    assert_eq!(binary_param(&[1, 2], oid::BOOL), Err("22023"));
    assert_eq!(binary_param(&[], oid::JSONB), Err("22023"));
    assert_eq!(binary_param(&[1, 0xff], oid::JSONB), Err("22021"));
    assert_eq!(binary_param(&[0xff], oid::JSON), Err("22021"));
    // An identifier of the catalogue reads as an integer, and only from its four bytes in binary.
    assert_eq!(binary_param(&[0, 0, 0, 1], oid::OID), Ok(Value::Int64(1)));
    assert_eq!(binary_param(&[0, 1], oid::OID), Err("22023"));
    assert_eq!(text_param("x", oid::OID), Err("22023"));
    // A type the node does not read: refused in binary, the client's text in text.
    assert_eq!(binary_param(&[0, 0, 0, 1], 4242), Err("22023"), "a type the node does not read");
    assert_eq!(text_param("1", 4242), Ok(Value::Utf8("1".into())));
}

#[test]
fn every_text_parameter_type_is_read_in_each_spelling() {
    for no in ["f", "false", "no", "off", "0", " F "] {
        assert_eq!(text_param(no, oid::BOOL), Ok(Value::Bool(false)), "{no}");
    }
    assert_eq!(text_param("maybe", oid::BOOL), Err("22023"));
    assert_eq!(text_param(" 12 ", oid::INT2), Ok(Value::Int64(12)));
    assert_eq!(text_param("2.5", oid::FLOAT4), Ok(Value::Float64(2.5)));
    assert_eq!(text_param("Infinity", oid::FLOAT8), Ok(Value::Float64(f64::INFINITY)));
    assert_eq!(text_param("-Infinity", oid::FLOAT8), Ok(Value::Float64(f64::NEG_INFINITY)));
    assert!(matches!(text_param("NaN", oid::FLOAT8), Ok(Value::Float64(v)) if v.is_nan()));
    assert_eq!(text_param("abc", oid::FLOAT8), Err("22023"));
    assert_eq!(text_param("[1]", oid::JSON), Ok(Value::Json("[1]".into())));
    assert_eq!(text_param("v", oid::VARCHAR), Ok(Value::Utf8("v".into())));
    assert_eq!(text_param("\\x00ff", oid::BYTEA), Ok(Value::Binary(vec![0, 255])));
    assert_eq!(text_param("\\xzz", oid::BYTEA), Err("22023"));
    assert_eq!(text_param("00ff", oid::BYTEA), Err("22023"));
}

#[test]
fn dates_follow_the_calendar_of_leap_years() {
    let date = |y, m, d| Ok(Value::Date(i32::try_from(days_from_civil(y, m, d)).unwrap()));
    assert_eq!(text_param("2024-02-29", oid::DATE), date(2024, 2, 29));
    assert_eq!(text_param("2000-02-29", oid::DATE), date(2000, 2, 29));
    assert_eq!(text_param("2026-04-30", oid::DATE), date(2026, 4, 30));
    for bad in
        ["2023-02-29", "2100-02-29", "2026-04-31", "2026-13-01", "2026-01", "x", "99999999-01-01"]
    {
        assert_eq!(text_param(bad, oid::DATE), Err("22023"), "{bad}");
    }
}

#[test]
fn instants_are_read_with_or_without_their_time_fraction_and_offset() {
    let at = |text| parse_timestamp(text, UTC);
    assert_eq!(at("2026-01-01"), Some(NEW_YEAR_2026));
    assert_eq!(at("2026-01-01 00:00"), Some(NEW_YEAR_2026));
    assert_eq!(at("2026-01-01 00:00:00.5"), Some(NEW_YEAR_2026 + 500_000));
    assert_eq!(at("2026-01-01 00:00:00.1234567"), Some(NEW_YEAR_2026 + 123_456));
    assert_eq!(at("2026-01-01 00:00:00+0530"), Some(NEW_YEAR_2026 - 19_800_000_000));
    assert_eq!(at("2026-01-01 00:00:00-03"), Some(NEW_YEAR_2026 + 10_800_000_000));
    for bad in [
        "2026-01-01 00:00:00.1234567890",
        "2026-01-01 24:00:00",
        "2026-01-01 00:60:00",
        "2026-01-01 aa:00:00",
        "2026-01-01 00",
        "x",
    ] {
        assert_eq!(at(bad), None, "{bad}");
    }
    assert_eq!(text_param("2026-01-01", oid::TIMESTAMP), Ok(Value::Timestamp(NEW_YEAR_2026)));
    assert_eq!(text_param("x", oid::TIMESTAMPTZ), Err("22023"));
}

#[test]
fn an_instant_past_what_its_microseconds_hold_is_refused_and_never_wrapped() {
    let at = |text| parse_timestamp(text, UTC);
    // The last year the protocol's instants reach is read; one past it, or a year of many digits, is refused.
    assert!(at("294246-12-31 23:59:59").is_some());
    for bad in [
        "294247-01-01",
        "99999999999999999-01-01",
        "9223372036854775807-01-01 00:00:00",
        "2026-01-01 00:00:00+99999999999999999:00",
        "2026-01-01 00:00:00+16",
        "2026-01-01 00:00:00+05:60",
    ] {
        assert_eq!(at(bad), None, "{bad}");
    }
    assert_eq!(text_param("99999999999999999-01-01", oid::TIMESTAMPTZ), Err("22023"));
    assert_eq!(text_param("99999999999999999-01-01", oid::DATE), Err("22023"));
}

#[test]
fn decimals_are_read_with_a_sign_a_point_or_neither() {
    assert_eq!(parse_decimal("+1.5"), Some((15, 1)));
    assert_eq!(parse_decimal(".5"), Some((5, 1)));
    assert_eq!(parse_decimal("5."), Some((5, 0)));
    assert_eq!(parse_decimal("  -0.50 "), Some((-50, 2)));
    for bad in ["", ".", "-", "1e3", "1.2.3"] {
        assert_eq!(parse_decimal(bad), None, "{bad:?}");
    }
    assert_eq!(parse_decimal(&"9".repeat(40)), None, "more digits than the decimal holds");
    assert_eq!(parse_decimal(&format!("0.{}", "0".repeat(256))), None, "a scale over 255");
    assert_eq!(text_param("+7", oid::NUMERIC), Ok(Value::Decimal { unscaled: 7, scale: 0 }));
}

/// A binary numeric cut before its sign, or whose digits scaled by their weight pass what a decimal holds, is refused
/// with SQLSTATE 22023 rather than wrapped; a second past 60 is refused too.
#[test]
fn a_binary_numeric_cut_before_its_sign_or_past_the_decimal_is_refused() {
    assert_eq!(binary_param(&[0, 0, 0, 0], oid::NUMERIC), Err("22023"), "no sign word");
    assert_eq!(binary_param(&[0, 0, 0, 0, 0], oid::NUMERIC), Err("22023"), "half a sign word");
    // 9999 at weight 9 is 9999 * 10^36, past the 128 bits of a decimal although 10^36 itself fits.
    let past = [0, 1, 0, 9, 0, 0, 0, 0, 0x27, 0x0f];
    assert_eq!(binary_param(&past, oid::NUMERIC), Err("22023"));
    // 9999 at weight 8 still fits.
    let fits = [0, 1, 0, 8, 0, 0, 0, 0, 0x27, 0x0f];
    assert_eq!(
        binary_param(&fits, oid::NUMERIC),
        Ok(Value::Decimal { unscaled: 9_999 * 10i128.pow(32), scale: 0 })
    );
    assert_eq!(parse_timestamp("2026-01-01 00:00:61", UTC), None);
    assert_eq!(parse_timestamp("2026-01-01 00:00:60", UTC), Some(NEW_YEAR_2026 + 60_000_000));
}
