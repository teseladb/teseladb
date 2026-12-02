//! `date_trunc` and the other functions of dates and times.

use std::rc::Rc;

use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, IntervalMonthDayNano};
use teseladb_columns::time::{TimeZone, Utc};
use teseladb_sqlfn::scalar::datetime;
use teseladb_sqlfn::scalar::datetime::to_timestamp::{
    ToTimestampMicrosFunc, ToTimestampMillisFunc, ToTimestampNanosFunc, ToTimestampSecondsFunc,
};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

use crate::{array, assert_error, call, invoke, rows, scalar};

fn text(value: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(value.to_string()))
}

#[test]
fn to_time_reads_a_column_of_every_kind_of_text_with_the_formats_given() -> Result<()> {
    let to_time = datetime::to_time();
    let nanos = |h: i64, m: i64, s: i64| {
        ScalarValue::Time64Nanosecond(Some(((h * 60 + m) * 60 + s) * 1_000_000_000))
    };
    for kind in [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View] {
        let values: Vec<ScalarValue> = [Some("10.20.30"), None]
            .iter()
            .map(|v| ScalarValue::Utf8(v.map(str::to_string)).cast_to(&kind).expect("a text"))
            .collect();
        let formats = [
            scalar(ScalarValue::Utf8View(None)),
            scalar(ScalarValue::LargeUtf8(Some("%H.%M.%S".into()))),
        ];
        let mut args = vec![array(values)];
        args.extend(formats);
        let result = call(&to_time, args, 2)?;
        assert_eq!(
            rows(&result),
            vec![nanos(10, 20, 30), ScalarValue::Time64Nanosecond(None)],
            "{kind}"
        );
    }
    assert_error(invoke(&to_time, vec![], 1), "requires 1 or more arguments");
    assert_error(invoke(&to_time, vec![scalar(ScalarValue::Int64(Some(1)))], 1), "to_time");
    assert_error(
        invoke(&to_time, vec![scalar(text("10:20:30")), scalar(ScalarValue::Int64(Some(1)))], 1),
        "to_time",
    );
    assert_error(
        invoke(&to_time, vec![scalar(text("10:20:30")), array(vec![text("%H:%M:%S")])], 1),
        "to_time",
    );
    Ok(())
}

fn scalar_result(value: ColumnarValue) -> ScalarValue {
    match value {
        ColumnarValue::Scalar(value) => value,
        ColumnarValue::Array(array) => {
            ScalarValue::try_from_array(array.as_ref(), 0).expect("one row")
        }
    }
}

/// Seconds since the epoch of a moment in UTC.
fn epoch(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
        .single()
        .expect("a moment of the calendar")
        .timestamp()
}

const GRANULARITIES: [&str; 5] = ["hour", "minute", "second", "millisecond", "microsecond"];

#[test]
fn date_trunc_cuts_times_of_day_of_every_unit() -> Result<()> {
    let trunc = datetime::date_trunc();
    // 03:25:45.123456789
    let nanos: [i64; 5] = [
        10_800_000_000_000,
        12_300_000_000_000,
        12_345_000_000_000,
        12_345_123_000_000,
        12_345_123_456_000,
    ];
    let micros: [i64; 5] =
        [10_800_000_000, 12_300_000_000, 12_345_000_000, 12_345_123_000, 12_345_123_456];
    let millis: [i32; 5] = [10_800_000, 12_300_000, 12_345_000, 12_345_123, 12_345_123];
    let seconds: [i32; 5] = [10_800, 12_300, 12_345, 12_345, 12_345];
    for (index, granularity) in GRANULARITIES.iter().enumerate() {
        let cases = [
            (
                ScalarValue::Time64Nanosecond(Some(12_345_123_456_789)),
                ScalarValue::Time64Nanosecond(Some(nanos[index])),
            ),
            (
                ScalarValue::Time64Microsecond(Some(12_345_123_456)),
                ScalarValue::Time64Microsecond(Some(micros[index])),
            ),
            (
                ScalarValue::Time32Millisecond(Some(12_345_123)),
                ScalarValue::Time32Millisecond(Some(millis[index])),
            ),
            (
                ScalarValue::Time32Second(Some(12_345)),
                ScalarValue::Time32Second(Some(seconds[index])),
            ),
        ];
        for (value, expected) in cases {
            let one = invoke(&trunc, vec![scalar(text(granularity)), scalar(value.clone())], 1)?;
            assert_eq!(scalar_result(one), expected, "{granularity} of {value:?}");
            let column =
                call(&trunc, vec![scalar(text(granularity)), array(vec![value.clone()])], 1)?;
            assert_eq!(rows(&column), vec![expected.clone()], "{granularity} of {value:?}");
        }
    }
    assert_error(
        invoke(&trunc, vec![scalar(text("day")), scalar(ScalarValue::Time32Second(Some(1)))], 1),
        "does not support 'day' granularity for Time types",
    );
    Ok(())
}

#[test]
fn date_trunc_cuts_timestamps_to_the_start_of_their_period() -> Result<()> {
    let trunc = datetime::date_trunc();
    // 2026-05-17 (a Sunday) 13:14:15 UTC.
    let moment = epoch(2026, 5, 17, 13, 14, 15);
    let cases = [
        ("year", epoch(2026, 1, 1, 0, 0, 0)),
        ("quarter", epoch(2026, 4, 1, 0, 0, 0)),
        ("month", epoch(2026, 5, 1, 0, 0, 0)),
        ("week", epoch(2026, 5, 11, 0, 0, 0)),
        ("day", epoch(2026, 5, 17, 0, 0, 0)),
        ("hour", epoch(2026, 5, 17, 13, 0, 0)),
        ("minute", epoch(2026, 5, 17, 13, 14, 0)),
        ("second", moment),
    ];
    for (granularity, expected) in cases {
        for zone in [None, Some("UTC"), Some("+00:00")] {
            let zone: Option<Rc<str>> = zone.map(Rc::from);
            let units = [
                (
                    ScalarValue::TimestampSecond(Some(moment), zone.clone()),
                    ScalarValue::TimestampSecond(Some(expected), zone.clone()),
                ),
                (
                    ScalarValue::TimestampMillisecond(Some(moment * 1_000 + 250), zone.clone()),
                    ScalarValue::TimestampMillisecond(Some(expected * 1_000), zone.clone()),
                ),
                (
                    ScalarValue::TimestampMicrosecond(Some(moment * 1_000_000), zone.clone()),
                    ScalarValue::TimestampMicrosecond(Some(expected * 1_000_000), zone.clone()),
                ),
                (
                    ScalarValue::TimestampNanosecond(Some(moment * 1_000_000_000), zone.clone()),
                    ScalarValue::TimestampNanosecond(Some(expected * 1_000_000_000), zone.clone()),
                ),
            ];
            for (value, expected) in units {
                let one =
                    invoke(&trunc, vec![scalar(text(granularity)), scalar(value.clone())], 1)?;
                assert_eq!(scalar_result(one), expected, "{granularity} of {value:?}");
                let column =
                    call(&trunc, vec![scalar(text(granularity)), array(vec![value.clone()])], 1)?;
                assert_eq!(rows(&column), vec![expected], "{granularity} of {value:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn date_trunc_takes_its_granularity_as_any_text_and_refuses_the_rest() -> Result<()> {
    let trunc = datetime::date_trunc();
    let moment = ScalarValue::TimestampSecond(Some(epoch(2026, 5, 17, 13, 14, 15)), None);
    let day = ScalarValue::TimestampSecond(Some(epoch(2026, 5, 17, 0, 0, 0)), None);
    for granularity in [
        ScalarValue::Utf8View(Some("DAY".to_string())),
        ScalarValue::LargeUtf8(Some("Day".to_string())),
    ] {
        let one = invoke(&trunc, vec![scalar(granularity), scalar(moment.clone())], 1)?;
        assert_eq!(scalar_result(one), day);
    }
    assert_error(
        invoke(&trunc, vec![scalar(ScalarValue::Utf8(None)), scalar(moment.clone())], 1),
        "must be non-null scalar Utf8",
    );
    assert_error(
        invoke(&trunc, vec![scalar(text("fortnight")), scalar(moment)], 1),
        "Unsupported date_trunc granularity",
    );
    assert_error(
        invoke(&trunc, vec![scalar(text("day")), array(vec![ScalarValue::Int64(Some(1))])], 1),
        "unsupported array type",
    );
    assert_error(
        invoke(&trunc, vec![scalar(text("day")), scalar(ScalarValue::Int64(Some(1)))], 1),
        "must be timestamp, time scalar or array",
    );
    let null = invoke(&trunc, vec![scalar(text("day")), scalar(ScalarValue::Null)], 1)?;
    assert_eq!(scalar_result(null), ScalarValue::TimestampNanosecond(None, None));
    let null_value = invoke(
        &trunc,
        vec![scalar(text("day")), scalar(ScalarValue::TimestampSecond(None, None))],
        1,
    )?;
    assert_eq!(scalar_result(null_value), ScalarValue::TimestampSecond(None, None));
    Ok(())
}

#[test]
fn date_bin_puts_times_of_day_into_quarter_hours() -> Result<()> {
    let bin = datetime::date_bin();
    let quarter = scalar(ScalarValue::IntervalMonthDayNano(Some(IntervalMonthDayNano::new(
        0,
        0,
        900_000_000_000,
    ))));
    // 03:25:45.123456789 falls into the quarter that starts at 03:15.
    let cases = [
        (ScalarValue::Time32Second(Some(12_345)), ScalarValue::Time32Second(Some(11_700))),
        (
            ScalarValue::Time32Millisecond(Some(12_345_123)),
            ScalarValue::Time32Millisecond(Some(11_700_000)),
        ),
        (
            ScalarValue::Time64Microsecond(Some(12_345_123_456)),
            ScalarValue::Time64Microsecond(Some(11_700_000_000)),
        ),
        (
            ScalarValue::Time64Nanosecond(Some(12_345_123_456_789)),
            ScalarValue::Time64Nanosecond(Some(11_700_000_000_000)),
        ),
    ];
    for (value, expected) in cases {
        let one = invoke(&bin, vec![quarter.clone(), scalar(value.clone())], 1)?;
        assert_eq!(scalar_result(one), expected, "{value:?}");
        let column = call(&bin, vec![quarter.clone(), array(vec![value.clone()])], 1)?;
        assert_eq!(rows(&column), vec![expected], "{value:?}");
    }
    let func = datetime::date_bin::DateBinFunc::new();
    let order = SortProperties::Ordered(SortOptions::default());
    let constant = ExprProperties::new_unknown().with_order(SortProperties::Singleton);
    let ordered = ExprProperties::new_unknown().with_order(order);
    assert_eq!(
        func.output_ordering(&[constant.clone(), ordered.clone(), constant.clone()])?,
        order
    );
    assert_eq!(
        func.output_ordering(&[constant, ordered.clone(), ExprProperties::new_unknown()])?,
        SortProperties::Unordered
    );
    Ok(())
}

#[test]
fn the_timestamp_functions_need_an_argument() {
    let options = ConfigOptions::default();
    for function in [
        datetime::to_timestamp(&options),
        datetime::to_timestamp_seconds(&options),
        datetime::to_timestamp_millis(&options),
        datetime::to_timestamp_micros(&options),
        datetime::to_timestamp_nanos(&options),
    ] {
        assert_error(invoke(&function, vec![], 1), "requires 1 or more arguments");
    }
}

#[test]
fn integer_seconds_keep_their_order_as_timestamps() -> Result<()> {
    let options = ConfigOptions::default();
    let functions: [Box<dyn ScalarUDFImpl>; 4] = [
        Box::new(ToTimestampSecondsFunc::new_with_config(&options)),
        Box::new(ToTimestampMillisFunc::new_with_config(&options)),
        Box::new(ToTimestampMicrosFunc::new_with_config(&options)),
        Box::new(ToTimestampNanosFunc::new_with_config(&options)),
    ];
    let order = SortProperties::Ordered(SortOptions::default());
    let integers = ExprProperties::new_unknown()
        .with_range(Interval::make_unbounded(&DataType::Int64)?)
        .with_order(order)
        .with_strictly_order_preserving(true);
    let texts =
        ExprProperties::new_unknown().with_range(Interval::make_unbounded(&DataType::Float64)?);
    for function in &functions {
        let name = function.name().to_string();
        assert_eq!(function.output_ordering(std::slice::from_ref(&integers))?, order, "{name}");
        assert!(function.preserves_lex_ordering(std::slice::from_ref(&integers))?, "{name}");
        assert!(function.strictly_order_preserving(std::slice::from_ref(&integers))?, "{name}");
        assert_eq!(
            function.output_ordering(std::slice::from_ref(&texts))?,
            SortProperties::Unordered,
            "{name}"
        );
        assert!(!function.preserves_lex_ordering(std::slice::from_ref(&texts))?, "{name}");
        assert!(!function.strictly_order_preserving(std::slice::from_ref(&texts))?, "{name}");
    }
    Ok(())
}

#[test]
fn decimal_seconds_become_nanoseconds_or_an_error_when_they_do_not_fit() -> Result<()> {
    let to_timestamp = datetime::to_timestamp(&ConfigOptions::default());
    // 1.2345678901 seconds: a scale past nanoseconds drops the extra digit.
    let fine = invoke(
        &to_timestamp,
        vec![scalar(ScalarValue::Decimal128(Some(12_345_678_901), 20, 10))],
        1,
    )?;
    assert_eq!(scalar_result(fine), ScalarValue::TimestampNanosecond(Some(1_234_567_890), None));
    for (value, scale) in [(1, -30), (10_i128.pow(30), 0), (10_000_000_000, 0)] {
        assert_error(
            invoke(&to_timestamp, vec![scalar(ScalarValue::Decimal128(Some(value), 38, scale))], 1),
            "overflows timestamp nanoseconds",
        );
    }
    Ok(())
}

#[test]
fn date_trunc_cuts_at_the_local_midnight_of_a_named_zone() -> Result<()> {
    let trunc = datetime::date_trunc();
    // 2026-07-01 01:30 in Madrid (summer, two hours ahead) is 2026-06-30 23:30 UTC.
    let moment = epoch(2026, 6, 30, 23, 30, 0);
    let local_midnight = epoch(2026, 6, 30, 22, 0, 0);
    let zone: Option<Rc<str>> = Some(Rc::from("Europe/Madrid"));
    let value = ScalarValue::TimestampSecond(Some(moment), zone.clone());
    let expected = ScalarValue::TimestampSecond(Some(local_midnight), zone);
    let one = invoke(&trunc, vec![scalar(text("day")), scalar(value.clone())], 1)?;
    assert_eq!(scalar_result(one), expected);
    let column = call(&trunc, vec![scalar(text("day")), array(vec![value])], 1)?;
    assert_eq!(rows(&column), vec![expected]);
    Ok(())
}

#[test]
fn to_timestamp_refuses_texts_past_nanoseconds_and_formats_it_cannot_read() {
    let to_timestamp = datetime::to_timestamp(&ConfigOptions::default());
    let past = "have to be between 1677-09-21T00:12:44.0 and 2262-04-11T23:47:16.854775804";
    assert_error(invoke(&to_timestamp, vec![scalar(text("3000-01-01T00:00:00"))], 1), past);
    assert_error(
        invoke(
            &to_timestamp,
            vec![scalar(text("3000-01-01 00:00:00")), scalar(text("%Y-%m-%d %H:%M:%S"))],
            1,
        ),
        past,
    );
    // A zone at the end of the format with no space in the text, and a format of an hour alone.
    assert_error(
        invoke(&to_timestamp, vec![scalar(text("2020")), scalar(text("%Y %Z"))], 1),
        "Error parsing timestamp from '2020'",
    );
    assert_error(
        invoke(&to_timestamp, vec![scalar(text("10")), scalar(text("%H"))], 1),
        "Error parsing timestamp from '10' using format '%H'",
    );
    // A constant text takes only constant formats.
    assert_error(
        invoke(&to_timestamp, vec![scalar(text("2020-01-01")), array(vec![text("%Y-%m-%d")])], 1),
        "Unsupported data type",
    );
}

#[test]
fn to_unixtime_keeps_the_order_of_integers_and_takes_formats_only_after_text() -> Result<()> {
    use teseladb_sqlfn::scalar::datetime::to_unixtime::ToUnixtimeFunc;
    let func = ToUnixtimeFunc::new();
    let order = SortProperties::Ordered(SortOptions::default());
    let integers = ExprProperties::new_unknown()
        .with_range(Interval::make_unbounded(&DataType::Int64)?)
        .with_order(order)
        .with_strictly_order_preserving(true);
    let floats =
        ExprProperties::new_unknown().with_range(Interval::make_unbounded(&DataType::Float64)?);
    assert_eq!(func.output_ordering(std::slice::from_ref(&integers))?, order);
    assert!(func.strictly_order_preserving(std::slice::from_ref(&integers))?);
    assert_eq!(func.output_ordering(std::slice::from_ref(&floats))?, SortProperties::Unordered);
    assert!(!func.preserves_lex_ordering(&[integers.clone(), integers.clone()])?);
    assert!(!func.strictly_order_preserving(&[integers.clone(), integers])?);

    let to_unixtime = datetime::to_unixtime();
    assert_error(
        invoke(&to_unixtime, vec![scalar(ScalarValue::Int64(Some(1))), scalar(text("%Y"))], 1),
        "only accepts format arguments with string input",
    );
    assert_error(
        invoke(&to_unixtime, vec![scalar(ScalarValue::Boolean(Some(true)))], 1),
        "Unsupported data type Boolean for function to_unixtime",
    );
    Ok(())
}
