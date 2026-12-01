//! The preimage of `date_trunc(granularity, column) = value` (025 FR-012): the range of the column's values that
//! truncate to the value, or none when no value or no fixed range does.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema, TimeUnit};
use teseladb_sqlfn::scalar::datetime::date_trunc;
use teseladb_sqlplan::common::{DFSchema, Result, ScalarValue};
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::expr::preimage::PreimageResult;
use teseladb_sqlplan::expr::simplify::SimplifyContext;
use teseladb_sqlplan::expr::{Expr, cast, col, lit};

/// Nanoseconds in a second, a day and a week.
const SECOND: i64 = 1_000_000_000;
const DAY: i64 = 86_400 * SECOND;
const WEEK: i64 = 7 * DAY;

/// 2024-01-01T00:00:00Z, a Monday, in nanoseconds: the start of every bucket.
const START: i64 = 1_704_067_200 * SECOND;

/// The units of a timestamp and the nanoseconds of each.
const UNITS: [(TimeUnit, i64); 4] = [
    (TimeUnit::Second, SECOND),
    (TimeUnit::Millisecond, 1_000_000),
    (TimeUnit::Microsecond, 1_000),
    (TimeUnit::Nanosecond, 1),
];

/// The granularities and the nanoseconds of their bucket starting at `START` (2024 is a leap year).
const GRANULARITIES: [(&str, i64); 10] = [
    ("microsecond", 1_000),
    ("millisecond", 1_000_000),
    ("second", SECOND),
    ("minute", 60 * SECOND),
    ("hour", 3_600 * SECOND),
    ("day", DAY),
    ("week", WEEK),
    ("month", 31 * DAY),
    ("quarter", 91 * DAY),
    ("year", 366 * DAY),
];

fn context(fields: Vec<Field>) -> Result<SimplifyContext> {
    let schema = DFSchema::try_from(Schema::new(fields))?;
    Ok(SimplifyContext::builder().with_schema(Rc::new(schema)).build())
}

fn timestamp(unit: TimeUnit, value: i64, tz: Option<&str>) -> ScalarValue {
    let tz: Option<Rc<str>> = tz.map(Rc::from);
    match unit {
        TimeUnit::Second => ScalarValue::TimestampSecond(Some(value), tz),
        TimeUnit::Millisecond => ScalarValue::TimestampMillisecond(Some(value), tz),
        TimeUnit::Microsecond => ScalarValue::TimestampMicrosecond(Some(value), tz),
        TimeUnit::Nanosecond => ScalarValue::TimestampNanosecond(Some(value), tz),
    }
}

/// The preimage of `date_trunc(granularity, column) = value`, as its column and range.
fn preimage(
    granularity: Expr,
    column: Expr,
    value: ScalarValue,
    info: &SimplifyContext,
) -> Result<Option<(Expr, Interval)>> {
    let result = date_trunc().preimage(&[granularity, column], &lit(value), info)?;
    Ok(match result {
        PreimageResult::None => None,
        PreimageResult::Range { expr, interval } => Some((expr, *interval)),
    })
}

#[test]
fn a_truncated_timestamp_equals_a_value_over_one_bucket_of_every_unit_and_granularity() -> Result<()>
{
    for (unit, unit_nanos) in UNITS {
        let info = context(vec![Field::new("ts", DataType::Timestamp(unit, None), true)])?;
        let lower = START / unit_nanos;
        for (granularity, nanos) in GRANULARITIES {
            // A granularity finer than the unit truncates nothing: its bucket is one unit wide.
            let upper = lower + (nanos / unit_nanos).max(1);
            let found = preimage(lit(granularity), col("ts"), timestamp(unit, lower, None), &info)?;
            let expected =
                Interval::try_new(timestamp(unit, lower, None), timestamp(unit, upper, None))?;
            assert_eq!(found, Some((col("ts"), expected)), "{unit:?} {granularity}");
        }
        // A value inside a bucket is never a truncation.
        let inside = timestamp(unit, lower + 1, None);
        assert_eq!(preimage(lit("year"), col("ts"), inside, &info)?, None, "{unit:?}");
    }
    Ok(())
}

#[test]
fn a_zone_keeps_calendar_buckets_only_in_utc() -> Result<()> {
    let unit = TimeUnit::Second;
    let lower = START / SECOND;
    let utc = context(vec![Field::new("ts", DataType::Timestamp(unit, Some("UTC".into())), true)])?;
    let found = preimage(lit("month"), col("ts"), timestamp(unit, lower, Some("UTC")), &utc)?;
    let expected = Interval::try_new(
        timestamp(unit, lower, Some("UTC")),
        timestamp(unit, lower + 31 * 86_400, Some("UTC")),
    )?;
    assert_eq!(found, Some((col("ts"), expected)));

    // Days in a zone with daylight saving are not all as long.
    let madrid = context(vec![Field::new(
        "ts",
        DataType::Timestamp(unit, Some("Europe/Madrid".into())),
        true,
    )])?;
    let value = timestamp(unit, lower, Some("Europe/Madrid"));
    assert_eq!(preimage(lit("day"), col("ts"), value, &madrid)?, None);
    Ok(())
}

#[test]
fn a_value_of_another_unit_or_zone_or_a_granularity_not_known_has_no_preimage() -> Result<()> {
    let info = context(vec![Field::new("ts", DataType::Timestamp(TimeUnit::Second, None), true)])?;
    let lower = START / SECOND;
    let other_unit = timestamp(TimeUnit::Millisecond, START / 1_000_000, None);
    assert_eq!(preimage(lit("day"), col("ts"), other_unit, &info)?, None);
    let other_zone = timestamp(TimeUnit::Second, lower, Some("UTC"));
    assert_eq!(preimage(lit("day"), col("ts"), other_zone, &info)?, None);
    let value = timestamp(TimeUnit::Second, lower, None);
    assert_eq!(preimage(lit("fortnight"), col("ts"), value.clone(), &info)?, None);
    assert_eq!(preimage(col("ts"), col("ts"), value.clone(), &info)?, None);
    // Not a timestamp: an integer column has no buckets.
    let ints = context(vec![Field::new("n", DataType::Int64, true)])?;
    assert_eq!(preimage(lit("day"), col("n"), value, &ints)?, None);
    // Not a timestamp literal.
    assert_eq!(preimage(lit("day"), col("ts"), ScalarValue::Int64(Some(lower)), &info)?, None);
    Ok(())
}

#[test]
fn a_truncated_date_equals_a_midnight_over_the_dates_of_its_bucket() -> Result<()> {
    let info = context(vec![Field::new("d", DataType::Date32, true)])?;
    let column = cast(col("d"), DataType::Timestamp(TimeUnit::Nanosecond, None));
    // 2024-01-01 is day 19,723 since the epoch.
    let day = 19_723;
    for (granularity, days) in [
        ("second", 1),
        ("hour", 1),
        ("day", 1),
        ("week", 7),
        ("month", 31),
        ("quarter", 91),
        ("year", 366),
    ] {
        let midnight = ScalarValue::TimestampNanosecond(Some(START), None);
        let found = preimage(lit(granularity), column.clone(), midnight, &info)?;
        let expected = Interval::try_new(
            ScalarValue::Date32(Some(day)),
            ScalarValue::Date32(Some(day + days)),
        )?;
        assert_eq!(found, Some((col("d"), expected)), "{granularity}");
    }
    // 2024-01-02 is a Tuesday, the 2nd of January: no week, month, quarter or year starts there.
    let tuesday = ScalarValue::TimestampNanosecond(Some(START + DAY), None);
    for granularity in ["week", "month", "quarter", "year"] {
        assert_eq!(preimage(lit(granularity), column.clone(), tuesday.clone(), &info)?, None);
    }
    // 2024-02-01 starts a month but no quarter or year.
    let february = ScalarValue::TimestampNanosecond(Some(START + 31 * DAY), None);
    for granularity in ["quarter", "year"] {
        assert_eq!(preimage(lit(granularity), column.clone(), february.clone(), &info)?, None);
    }
    // A time other than midnight is never the truncation of a date.
    let noon = ScalarValue::TimestampNanosecond(Some(START + DAY / 2), None);
    assert_eq!(preimage(lit("day"), column.clone(), noon, &info)?, None);
    // A literal of another unit is not the cast date.
    let seconds = ScalarValue::TimestampSecond(Some(START / SECOND), None);
    assert_eq!(preimage(lit("day"), column, seconds, &info)?, None);
    // A cast to another unit is a timestamp like any other: the range is of the cast, not of the date.
    let to_micros = cast(col("d"), DataType::Timestamp(TimeUnit::Microsecond, None));
    let micros = |v: i64| ScalarValue::TimestampMicrosecond(Some(v), None);
    let found = preimage(lit("day"), to_micros.clone(), micros(START / 1_000), &info)?;
    let expected = Interval::try_new(micros(START / 1_000), micros((START + DAY) / 1_000))?;
    assert_eq!(found, Some((to_micros, expected)));
    // A cast of a column that is not a date: its range is of the cast timestamp.
    let ints = context(vec![Field::new("t", DataType::Int64, true)])?;
    let of_int = cast(col("t"), DataType::Timestamp(TimeUnit::Nanosecond, None));
    let nanos = |v: i64| ScalarValue::TimestampNanosecond(Some(v), None);
    let found = preimage(lit("day"), of_int.clone(), nanos(START), &ints)?;
    assert_eq!(found, Some((of_int, Interval::try_new(nanos(START), nanos(START + DAY))?)));
    Ok(())
}

#[test]
fn a_truncated_time_equals_a_value_over_one_bucket_of_its_unit() -> Result<()> {
    for (kind, value, step, scalar) in [
        (
            DataType::Time32(TimeUnit::Second),
            3_600_i64,
            60_i64,
            (|v: i64| ScalarValue::Time32Second(Some(v as i32))) as fn(i64) -> ScalarValue,
        ),
        (DataType::Time32(TimeUnit::Millisecond), 3_600_000, 60_000, |v| {
            ScalarValue::Time32Millisecond(Some(v as i32))
        }),
        (DataType::Time64(TimeUnit::Microsecond), 3_600_000_000, 60_000_000, |v| {
            ScalarValue::Time64Microsecond(Some(v))
        }),
        (DataType::Time64(TimeUnit::Nanosecond), 3_600 * SECOND, 60 * SECOND, |v| {
            ScalarValue::Time64Nanosecond(Some(v))
        }),
    ] {
        let info = context(vec![Field::new("t", kind.clone(), true)])?;
        let found = preimage(lit("minute"), col("t"), scalar(value), &info)?;
        let expected = Interval::try_new(scalar(value), scalar(value + step))?;
        assert_eq!(found, Some((col("t"), expected)), "{kind}");
        // Not on a minute.
        assert_eq!(preimage(lit("minute"), col("t"), scalar(value + 1), &info)?, None, "{kind}");
        // A day is no bucket of a time of day.
        assert_eq!(preimage(lit("day"), col("t"), scalar(value), &info)?, None, "{kind}");
    }
    // A granularity finer than the unit is one unit wide.
    let info = context(vec![Field::new("t", DataType::Time32(TimeUnit::Second), true)])?;
    let found = preimage(lit("millisecond"), col("t"), ScalarValue::Time32Second(Some(7)), &info)?;
    let expected =
        Interval::try_new(ScalarValue::Time32Second(Some(7)), ScalarValue::Time32Second(Some(8)))?;
    assert_eq!(found, Some((col("t"), expected)));
    // A value of another unit.
    let other = ScalarValue::Time64Nanosecond(Some(7 * SECOND));
    assert_eq!(preimage(lit("second"), col("t"), other, &info)?, None);
    Ok(())
}
