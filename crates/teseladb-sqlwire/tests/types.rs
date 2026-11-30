//! The text and binary form of each type of `contracts/bi-wire.md`, in results and in parameters (025 FR-041,
//! FR-069).

use teseladb_sqlwire::types::{
    ColumnType, Context, FORMAT_BINARY, FORMAT_TEXT, Value, civil_from_days, days_from_civil, oid,
    parse_param, to_binary, to_text,
};

const UTC: Context = Context { offset_seconds: 0 };

fn text(v: Value, ty: ColumnType) -> Option<String> {
    to_text(&v, &ty, UTC)
}

#[test]
fn each_column_type_is_announced_as_the_contract_says() {
    let cases = [
        (ColumnType::Boolean, 16, 1),
        (ColumnType::Int64, 20, 8),
        (ColumnType::Float64, 701, 8),
        (ColumnType::Decimal { scale: 2 }, 1700, -1),
        (ColumnType::Utf8, 25, -1),
        (ColumnType::Timestamp, 1184, 8),
        (ColumnType::Date, 1082, 4),
        (ColumnType::ObjectId, 25, -1),
        (ColumnType::Binary, 17, -1),
        (ColumnType::Struct, 3802, -1),
        (ColumnType::List(Box::new(ColumnType::Int64)), 1016, -1),
        (ColumnType::List(Box::new(ColumnType::Utf8)), 1009, -1),
        (ColumnType::List(Box::new(ColumnType::Struct)), 3802, -1),
    ];
    for (ty, expected_oid, size) in cases {
        assert_eq!((ty.oid(), ty.size()), (expected_oid, size), "{ty:?}");
    }
}

#[test]
fn values_are_written_as_text_as_the_tools_read_them() {
    assert_eq!(text(Value::Bool(true), ColumnType::Boolean).as_deref(), Some("t"));
    assert_eq!(text(Value::Bool(false), ColumnType::Boolean).as_deref(), Some("f"));
    assert_eq!(text(Value::Int64(-42), ColumnType::Int64).as_deref(), Some("-42"));
    assert_eq!(text(Value::Float64(0.1), ColumnType::Float64).as_deref(), Some("0.1"));
    assert_eq!(text(Value::Float64(f64::NAN), ColumnType::Float64).as_deref(), Some("NaN"));
    assert_eq!(
        text(Value::Float64(f64::NEG_INFINITY), ColumnType::Float64).as_deref(),
        Some("-Infinity")
    );
    let d =
        |unscaled, scale| text(Value::Decimal { unscaled, scale }, ColumnType::Decimal { scale });
    assert_eq!(d(12_345, 2).as_deref(), Some("123.45"));
    assert_eq!(d(-5, 3).as_deref(), Some("-0.005"));
    assert_eq!(d(7, 0).as_deref(), Some("7"));
    assert_eq!(text(Value::Utf8("ñ".into()), ColumnType::Utf8).as_deref(), Some("ñ"));
    assert_eq!(text(Value::Date(0), ColumnType::Date).as_deref(), Some("1970-01-01"));
    // The day before 0001-01-01 is the last of the year 1 before Christ.
    assert_eq!(text(Value::Date(-719_163), ColumnType::Date).as_deref(), Some("0001-12-31 BC"));
    let at = 1_767_225_600_000_000 + 1_500; // 2026-01-01 00:00:00.0015 UTC
    assert_eq!(
        text(Value::Timestamp(at), ColumnType::Timestamp).as_deref(),
        Some("2026-01-01 00:00:00.0015+00")
    );
    let madrid = Context { offset_seconds: 3600 };
    assert_eq!(
        to_text(&Value::Timestamp(at), &ColumnType::Timestamp, madrid).as_deref(),
        Some("2026-01-01 01:00:00.0015+01")
    );
    let kolkata = Context { offset_seconds: -(5 * 3600 + 1800) };
    assert_eq!(
        to_text(&Value::Timestamp(1_767_225_600_000_000), &ColumnType::Timestamp, kolkata)
            .as_deref(),
        Some("2025-12-31 18:30:00-05:30")
    );
    let id = [0x65, 0x0f, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    assert_eq!(
        text(Value::ObjectId(id), ColumnType::ObjectId).as_deref(),
        Some("650f00010203040506070809")
    );
    assert_eq!(
        text(Value::Binary(vec![0xde, 0xad]), ColumnType::Binary).as_deref(),
        Some("\\xdead")
    );
    assert_eq!(
        text(Value::Json("{\"a\": 1}".into()), ColumnType::Struct).as_deref(),
        Some("{\"a\": 1}")
    );
    assert_eq!(text(Value::Null, ColumnType::Int64), None);
}

#[test]
fn lists_are_written_as_arrays_with_their_elements_quoted_when_needed() {
    let list = |items| text(Value::List(items), ColumnType::List(Box::new(ColumnType::Utf8)));
    assert_eq!(
        list(vec![Value::Utf8("a".into()), Value::Utf8("b".into())]).as_deref(),
        Some("{a,b}")
    );
    assert_eq!(
        list(vec![
            Value::Utf8("a,b".into()),
            Value::Null,
            Value::Utf8(String::new()),
            Value::Utf8("q\"\\".into())
        ])
        .as_deref(),
        Some("{\"a,b\",NULL,\"\",\"q\\\"\\\\\"}")
    );
    assert_eq!(list(vec![Value::Utf8("null".into())]).as_deref(), Some("{\"null\"}"));
    assert_eq!(list(Vec::new()).as_deref(), Some("{}"));
}

#[test]
fn values_are_written_in_binary_with_the_epoch_of_two_thousand() {
    let b = |v: Value, ty: ColumnType| to_binary(&v, &ty, UTC).unwrap();
    assert_eq!(b(Value::Bool(true), ColumnType::Boolean), [1]);
    assert_eq!(b(Value::Int64(1), ColumnType::Int64), [0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(b(Value::Float64(1.5), ColumnType::Float64), 1.5f64.to_bits().to_be_bytes());
    assert_eq!(b(Value::Date(10_957), ColumnType::Date), [0, 0, 0, 0]);
    assert_eq!(b(Value::Timestamp(946_684_800_000_001), ColumnType::Timestamp), 1i64.to_be_bytes());
    assert_eq!(b(Value::Json("{}".into()), ColumnType::Struct), [1, b'{', b'}']);
    // 123.45: two base-10000 digits, 123 and 4500, weight 0, positive, scale 2.
    assert_eq!(
        b(Value::Decimal { unscaled: 12_345, scale: 2 }, ColumnType::Decimal { scale: 2 }),
        [0, 2, 0, 0, 0, 0, 0, 2, 0, 123, 0x11, 0x94]
    );
    let array = b(
        Value::List(vec![Value::Int64(7), Value::Null]),
        ColumnType::List(Box::new(ColumnType::Int64)),
    );
    let mut expected = Vec::new();
    for word in [1i32, 1, 20, 2, 1, 8] {
        expected.extend_from_slice(&word.to_be_bytes());
    }
    expected.extend_from_slice(&7i64.to_be_bytes());
    expected.extend_from_slice(&(-1i32).to_be_bytes());
    assert_eq!(array, expected);
}

#[test]
fn each_value_reads_back_as_a_parameter_in_both_formats() {
    let cases = [
        (Value::Bool(true), ColumnType::Boolean, oid::BOOL),
        (Value::Int64(i64::MIN), ColumnType::Int64, oid::INT8),
        (Value::Float64(-0.000_123), ColumnType::Float64, oid::FLOAT8),
        (
            Value::Decimal { unscaled: -1_234_567_890_123, scale: 4 },
            ColumnType::Decimal { scale: 4 },
            oid::NUMERIC,
        ),
        (Value::Decimal { unscaled: 5, scale: 6 }, ColumnType::Decimal { scale: 6 }, oid::NUMERIC),
        (Value::Decimal { unscaled: 0, scale: 2 }, ColumnType::Decimal { scale: 2 }, oid::NUMERIC),
        (
            Value::Decimal { unscaled: 1_000_000, scale: 0 },
            ColumnType::Decimal { scale: 0 },
            oid::NUMERIC,
        ),
        (Value::Utf8("año".into()), ColumnType::Utf8, oid::TEXT),
        (Value::Timestamp(1_767_225_600_123_456), ColumnType::Timestamp, oid::TIMESTAMPTZ),
        (Value::Timestamp(-86_400_000_000), ColumnType::Timestamp, oid::TIMESTAMPTZ),
        (Value::Date(20_000), ColumnType::Date, oid::DATE),
        (Value::Binary(vec![0, 255, 7]), ColumnType::Binary, oid::BYTEA),
        (Value::Json("{\"x\":[1]}".into()), ColumnType::Struct, oid::JSONB),
    ];
    for (value, ty, type_oid) in cases {
        let as_text = to_text(&value, &ty, UTC).unwrap();
        assert_eq!(
            parse_param(Some(as_text.as_bytes()), type_oid, FORMAT_TEXT, UTC).unwrap(),
            value,
            "text {as_text}"
        );
        let as_binary = to_binary(&value, &ty, UTC).unwrap();
        assert_eq!(
            parse_param(Some(&as_binary), type_oid, FORMAT_BINARY, UTC).unwrap(),
            value,
            "binary {value:?}"
        );
    }
    assert_eq!(parse_param(None, oid::INT8, FORMAT_BINARY, UTC).unwrap(), Value::Null);
}

#[test]
fn parameters_of_shorter_types_and_of_unspecified_type_are_taken() {
    assert_eq!(
        parse_param(Some(&7i32.to_be_bytes()), oid::INT4, FORMAT_BINARY, UTC).unwrap(),
        Value::Int64(7)
    );
    assert_eq!(
        parse_param(Some(&(-2i16).to_be_bytes()), oid::INT2, FORMAT_BINARY, UTC).unwrap(),
        Value::Int64(-2)
    );
    assert_eq!(
        parse_param(Some(b"x"), oid::UNSPECIFIED, FORMAT_TEXT, UTC).unwrap(),
        Value::Utf8("x".into())
    );
    for yes in ["t", "true", "on", "1", "YES"] {
        assert_eq!(
            parse_param(Some(yes.as_bytes()), oid::BOOL, FORMAT_TEXT, UTC).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn a_timestamp_parameter_without_offset_is_in_the_sessions_zone() {
    let madrid = Context { offset_seconds: 3600 };
    let got =
        parse_param(Some(b"2026-01-01 01:00:00"), oid::TIMESTAMPTZ, FORMAT_TEXT, madrid).unwrap();
    assert_eq!(got, Value::Timestamp(1_767_225_600_000_000));
    let got =
        parse_param(Some(b"2026-01-01T00:00:00Z"), oid::TIMESTAMPTZ, FORMAT_TEXT, madrid).unwrap();
    assert_eq!(got, Value::Timestamp(1_767_225_600_000_000));
    let got =
        parse_param(Some(b"2026-01-01 05:30:00+05:30"), oid::TIMESTAMPTZ, FORMAT_TEXT, madrid)
            .unwrap();
    assert_eq!(got, Value::Timestamp(1_767_225_600_000_000));
}

#[test]
fn a_parameter_that_does_not_read_as_its_type_is_an_error_with_its_sqlstate() {
    for (bytes, type_oid, format) in [
        (&b"x"[..], oid::INT8, FORMAT_TEXT),
        (b"2026-02-30", oid::DATE, FORMAT_TEXT),
        (b"\\xabc", oid::BYTEA, FORMAT_TEXT),
        (b"1e3", oid::NUMERIC, FORMAT_TEXT),
        (&[0, 1, 2], oid::INT8, FORMAT_BINARY),
        (&[0, 1, 0, 0, 0xC0, 0, 0, 0, 0, 1], oid::NUMERIC, FORMAT_BINARY),
        (&[2, b'{', b'}'], oid::JSONB, FORMAT_BINARY),
    ] {
        let err = parse_param(Some(bytes), type_oid, format, UTC).unwrap_err();
        assert_eq!(err.code, "22023", "{bytes:?} as {type_oid}");
    }
    let err = parse_param(Some(&[0xff]), oid::TEXT, FORMAT_TEXT, UTC).unwrap_err();
    assert_eq!(err.code, "22021");
}

#[test]
fn parameters_of_the_types_drivers_bind_beyond_the_contracts_are_taken() {
    // The catalogue's identifiers, in both formats, as the drivers' metadata queries bind them.
    assert_eq!(
        parse_param(Some(&1259u32.to_be_bytes()), oid::OID, FORMAT_BINARY, UTC).unwrap(),
        Value::Int64(1259)
    );
    assert_eq!(parse_param(Some(b"1259"), oid::OID, FORMAT_TEXT, UTC).unwrap(), Value::Int64(1259));
    // A UUID in binary goes to the statement as its text.
    let uuid: Vec<u8> = (0u8..16).collect();
    assert_eq!(
        parse_param(Some(&uuid), oid::UUID, FORMAT_BINARY, UTC).unwrap(),
        Value::Utf8("00010203-0405-0607-0809-0a0b0c0d0e0f".into())
    );
    for type_oid in [oid::NAME, oid::BPCHAR] {
        assert_eq!(
            parse_param(Some(b"orders"), type_oid, FORMAT_BINARY, UTC).unwrap(),
            Value::Utf8("orders".into())
        );
    }
    // In text, a type the node does not read itself is the client's text, which the statement converts.
    for type_oid in [oid::UUID, 1083, oid::INT8_ARRAY, 4242] {
        assert_eq!(
            parse_param(Some(b"{1,2}"), type_oid, FORMAT_TEXT, UTC).unwrap(),
            Value::Utf8("{1,2}".into()),
            "{type_oid}"
        );
    }
    // In binary an unknown type still cannot be read.
    assert_eq!(parse_param(Some(&[1]), 4242, FORMAT_BINARY, UTC).unwrap_err().code, "22023");
}

#[test]
fn times_of_day_are_announced_and_written_as_the_protocol_writes_them() {
    assert_eq!((ColumnType::Time.oid(), ColumnType::Time.size()), (1083, 8));
    assert_eq!(ColumnType::List(Box::new(ColumnType::Time)).oid(), 1183);
    for (micros, expected) in [
        (0, "00:00:00"),
        (45_296_000_000, "12:34:56"),
        (45_296_500_000, "12:34:56.5"),
        (86_399_999_999, "23:59:59.999999"),
    ] {
        assert_eq!(text(Value::Time(micros), ColumnType::Time).as_deref(), Some(expected));
    }
    let value = Value::Time(45_296_000_001);
    let bytes = to_binary(&value, &ColumnType::Time, UTC).unwrap();
    assert_eq!(bytes, 45_296_000_001i64.to_be_bytes().to_vec());
    assert_eq!(parse_param(Some(&bytes), oid::TIME, FORMAT_BINARY, UTC).unwrap(), value);
}

#[test]
fn intervals_are_announced_and_written_as_the_protocol_writes_them() {
    let ty = ColumnType::Interval;
    assert_eq!((ty.oid(), ty.size()), (1186, 16));
    assert_eq!(ColumnType::List(Box::new(ColumnType::Interval)).oid(), 1187);
    let interval = |months, days, micros| Value::Interval { months, days, micros };
    for (value, expected) in [
        (interval(0, 0, 0), "00:00:00"),
        (interval(14, 3, 14_706_500_000), "1 year 2 mons 3 days 04:05:06.5"),
        (interval(1, 1, 0), "1 mon 1 day"),
        (interval(0, 0, -1_000_000), "-00:00:01"),
        (interval(-14, 3, 3_600_000_000), "-1 years -2 mons +3 days 01:00:00"),
        (interval(0, -1, 3_600_000_000), "-1 days +01:00:00"),
        (interval(0, 2, -60_000_000), "2 days -00:01:00"),
        (interval(0, 0, 90_000_000_000), "25:00:00"),
    ] {
        assert_eq!(text(value, ColumnType::Interval).as_deref(), Some(expected), "{expected}");
    }
    // Binary: the time in microseconds, the days, the months; and it reads back as a parameter.
    let value = interval(14, -3, 1_500_000);
    let bytes = to_binary(&value, &ty, UTC).unwrap();
    let mut expected = 1_500_000i64.to_be_bytes().to_vec();
    expected.extend_from_slice(&(-3i32).to_be_bytes());
    expected.extend_from_slice(&14i32.to_be_bytes());
    assert_eq!(bytes, expected);
    assert_eq!(parse_param(Some(&bytes), oid::INTERVAL, FORMAT_BINARY, UTC).unwrap(), value);
    // In text the statement converts it, as an untyped text.
    assert_eq!(
        parse_param(Some(b"1 day"), oid::INTERVAL, FORMAT_TEXT, UTC).unwrap(),
        Value::Utf8("1 day".into())
    );
}

#[test]
fn the_calendar_goes_both_ways_over_any_day() {
    for days in (-1_000_000..1_000_000).step_by(997) {
        let (y, m, d) = civil_from_days(days);
        assert_eq!(days_from_civil(y, m, d), days);
    }
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(10_957), (2000, 1, 1));
}
