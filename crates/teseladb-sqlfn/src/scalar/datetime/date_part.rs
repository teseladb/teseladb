// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use std::str::FromStr;

use crate::num::AsPrimitive;
use teseladb_columns::array::temporal_conversions::{
    MICROSECONDS, MILLISECONDS, NANOSECONDS, SECONDS_IN_DAY, as_datetime_with_timezone,
    timestamp_ms_to_datetime, timestamp_ns_to_datetime, timestamp_s_to_datetime,
    timestamp_us_to_datetime,
};
use teseladb_columns::array::timezone::Tz;
use teseladb_columns::array::{
    Array, ArrayRef, Float64Array, Int32Array, Int64Array, PrimitiveArray,
};
use teseladb_columns::compute::{DatePart, cast, date_part};
use teseladb_columns::datatypes::DataType::{
    Date32, Date64, Duration, Interval, Time32, Time64, Timestamp,
};
use teseladb_columns::datatypes::TimeUnit::{Microsecond, Millisecond, Nanosecond, Second};
use teseladb_columns::datatypes::{
    ArrowPrimitiveType, ArrowTimestampType, DataType, Field, FieldRef, Int32Type, Int64Type,
    IntervalUnit as ArrowIntervalUnit, Time32MillisecondType, Time32SecondType,
    Time64MicrosecondType, Time64NanosecondType, TimestampMicrosecondType,
    TimestampMillisecondType, TimestampNanosecondType, TimestampSecondType,
};
use teseladb_columns::time::{Datelike, NaiveDate, NaiveDateTime, Offset, TimeZone, Timelike, Utc};
use teseladb_sqlplan::common::types::{NativeType, logical_date};

use crate::scalar::datetime::common::parse_tz;
use teseladb_sqlplan::common::{
    Result, ScalarValue,
    cast::{
        as_date32_array, as_date64_array, as_duration_microsecond_array,
        as_duration_millisecond_array, as_duration_nanosecond_array, as_duration_second_array,
        as_interval_dt_array, as_interval_mdn_array, as_interval_ym_array, as_primitive_array,
        as_time32_millisecond_array, as_time32_second_array, as_time64_microsecond_array,
        as_time64_nanosecond_array, as_timestamp_microsecond_array, as_timestamp_millisecond_array,
        as_timestamp_nanosecond_array, as_timestamp_second_array,
    },
    types::logical_string,
    utils::take_function_args,
};
use teseladb_sqlplan::expr::preimage::PreimageResult;
use teseladb_sqlplan::expr::simplify::SimplifyContext;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDFImpl,
    Signature, TypeSignature, Volatility, interval_arithmetic,
};
use teseladb_sqlplan::expr_common::signature::{Coercion, TypeSignatureClass};
use teseladb_sqlplan::{exec_err, internal_err};

/// The SQL function `date_part`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct DatePartFunc {
    signature: Signature,
    aliases: Vec<String>,
}

impl DatePartFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Time and Date Functions"), "Returns the specified part of the date as an integer.".to_string(), "date_part(part, expression)".to_string())
                .with_sql_example(r#"```sql
> SELECT date_part('year', '2024-05-01T00:00:00');
+-----------------------------------------------------+
| date_part(Utf8("year"),Utf8("2024-05-01T00:00:00")) |
+-----------------------------------------------------+
| 2024                                                |
+-----------------------------------------------------+
> SELECT extract(day FROM timestamp '2024-05-01T00:00:00');
+----------------------------------------------------+
| date_part(Utf8("DAY"),Utf8("2024-05-01T00:00:00")) |
+----------------------------------------------------+
| 1                                                  |
+----------------------------------------------------+
> SELECT date_part('timezone', TIMESTAMP '2024-07-01T12:00:00' AT TIME ZONE 'Europe/Brussels') AS utc_offset_seconds;
+--------------------+
| utc_offset_seconds |
+--------------------+
| 7200               |
+--------------------+
```"#)
                .with_alternative_syntax("extract(field FROM source)")
                .with_argument("part", r#"Part of the date to return. The following date parts are supported:

    - year
    - isoyear (ISO 8601 week-numbering year)
    - quarter (emits value in inclusive range [1, 4] based on which quartile of the year the date is in)
    - month
    - week (week of the year)
    - day (day of the month)
    - hour
    - minute
    - second
    - millisecond
    - microsecond
    - nanosecond
    - dow (day of the week where Sunday is 0)
    - doy (day of the year)
    - epoch (seconds since Unix epoch for timestamps/dates, total seconds for intervals)
    - isodow (ISO 8601 day of the week where Monday is 1 and Sunday is 7)
    - timezone (UTC offset in seconds)
    - timezone_hour (whole hours of the UTC offset)
    - timezone_minute (whole minutes of the UTC offset, excluding the hours)

    The `timezone`, `timezone_hour` and `timezone_minute` parts are only defined for timestamps that carry a timezone; extracting them from a timezone-naive timestamp, a date, a time or an interval is an error. They report the offset that applies at that instant, so they follow daylight saving time: `Europe/Brussels` yields `3600` in January and `7200` in July. For a negative offset each non-zero part carries the sign, so `America/St_Johns` in January yields `-3` hours and `-30` minutes. An offset smaller than one hour has a zero hour part, which cannot show a sign: `Africa/Monrovia` before 1972 yields `0` hours and `-43` minutes.
"#)
                .with_argument("expression", "Time expression to operate on. Can be a constant, column, or function.")
                .build()
        })
    }
}

impl Default for DatePartFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl DatePartFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_implicit(
                            TypeSignatureClass::Timestamp,
                            vec![TypeSignatureClass::Native(logical_string())],
                            NativeType::Timestamp(Nanosecond, None),
                        ),
                    ]),
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Native(logical_date())),
                    ]),
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Time),
                    ]),
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Interval),
                    ]),
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Duration),
                    ]),
                ],
                Volatility::Immutable,
            ),
            aliases: vec![String::from("datepart")],
        }
    }
}

impl ScalarUDFImpl for DatePartFunc {
    fn name(&self) -> &str {
        "date_part"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be called instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let [field, _] = take_function_args(self.name(), args.scalar_arguments)?;
        let nullable = args.arg_fields[1].is_nullable();

        field
            .and_then(|sv| {
                sv.try_as_str().flatten().filter(|s| !s.is_empty()).map(|part| {
                    // The integer parts are NULL for values arrow can't
                    // convert or that overflow, even when the input is
                    // not NULL
                    if is_epoch(part) {
                        Field::new(self.name(), DataType::Float64, nullable)
                    } else if is_nanosecond(part) {
                        // See notes on [subsecond_part] for rationale
                        Field::new(self.name(), DataType::Int64, true)
                    } else {
                        Field::new(self.name(), DataType::Int32, true)
                    }
                })
            })
            .map(Rc::new)
            .map_or_else(|| exec_err!("{} requires non-empty constant string", self.name()), Ok)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let args = args.args;
        let [part, array] = take_function_args(self.name(), args)?;

        let part = if let ColumnarValue::Scalar(ScalarValue::Utf8(Some(v))) = part {
            v
        } else if let ColumnarValue::Scalar(ScalarValue::Utf8View(Some(v))) = part {
            v
        } else {
            return exec_err!("First argument of `DATE_PART` must be non-null scalar Utf8");
        };

        let is_scalar = matches!(array, ColumnarValue::Scalar(_));

        let array = match array {
            ColumnarValue::Array(array) => Rc::clone(&array),
            ColumnarValue::Scalar(scalar) => scalar.to_array()?,
        };

        let part_trim = part_normalization(&part);

        let arr = match DatePart::from_str(part_trim) {
            Ok(part @ (DatePart::Millisecond | DatePart::Microsecond | DatePart::Nanosecond)) => {
                subsecond_part(array.as_ref(), part)?
            }
            Ok(part) => date_part(array.as_ref(), part)?,
            Err(_) if is_epoch(part_trim) => epoch(array.as_ref())?,
            // `timezone`, `timezone_hour` and `timezone_minute` have no
            // `DatePart` equivalent, so they are resolved once `DatePart::from_str`
            // has failed. `TimezonePart::parse` matches lowercase spellings only.
            Err(_) => match TimezonePart::parse(&part_trim.to_lowercase()) {
                Some(tz_part) => timezone_part(array.as_ref(), tz_part)?,
                None => return exec_err!("Date part '{part}' not supported"),
            },
        };

        Ok(if is_scalar {
            ColumnarValue::Scalar(ScalarValue::try_from_array(arr.as_ref(), 0)?)
        } else {
            ColumnarValue::Array(arr)
        })
    }

    // Only casting the year is supported since pruning other date parts is not possible
    // date_part(col, YEAR) = 2024 => col >= '2024-01-01' and col < '2025-01-01'
    // But for anything less than YEAR simplifying is not possible without specifying the bigger interval
    // date_part(col, MONTH) = 1 => col = '2023-01-01' or col = '2024-01-01' or ... or col = '3000-01-01'
    fn preimage(
        &self,
        args: &[Expr],
        lit_expr: &Expr,
        info: &SimplifyContext,
    ) -> Result<PreimageResult> {
        let [part, col_expr] = take_function_args(self.name(), args)?;

        // Get the date part from the part argument
        let date_part = part
            .as_literal()
            .and_then(|sv| sv.try_as_str().flatten())
            .map(part_normalization)
            .and_then(|s| DatePart::from_str(s).ok());

        // only support extracting year
        match date_part {
            Some(DatePart::Year) => (),
            _ => return Ok(PreimageResult::None),
        }

        // Check if the argument is a literal (e.g. date_part(YEAR, col) = 2024)
        let Some(argument_literal) = lit_expr.as_literal() else {
            return Ok(PreimageResult::None);
        };

        // Extract i32 year from Scalar value
        let year = match argument_literal {
            ScalarValue::Int32(Some(y)) => *y,
            _ => return Ok(PreimageResult::None),
        };

        // Can only extract year from Date32/64 and Timestamp column
        let target_type = match info.get_data_type(col_expr)? {
            Date32 | Date64 | Timestamp(_, _) => &info.get_data_type(col_expr)?,
            _ => return Ok(PreimageResult::None),
        };

        // Compute the Interval bounds
        let Some(start_time) = NaiveDate::from_ymd_opt(year, 1, 1) else {
            return Ok(PreimageResult::None);
        };
        let Some(end_time) = start_time.with_year(year + 1) else {
            return Ok(PreimageResult::None);
        };

        // Convert to ScalarValues
        let (Some(lower), Some(upper)) = (
            ScalarValue::try_from_date(start_time, target_type),
            ScalarValue::try_from_date(end_time, target_type),
        ) else {
            return Ok(PreimageResult::None);
        };
        let interval = Box::new(interval_arithmetic::Interval::try_new(lower, upper)?);

        Ok(PreimageResult::Range { expr: col_expr.clone(), interval })
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn is_epoch(part: &str) -> bool {
    let part = part_normalization(part);
    matches!(part.to_lowercase().as_str(), "epoch")
}

fn is_nanosecond(part: &str) -> bool {
    DatePart::from_str(part_normalization(part))
        .map(|p| matches!(p, DatePart::Nanosecond))
        .unwrap_or(false)
}

/// The `timezone`, `timezone_hour` and `timezone_minute` fields, which report
/// the UTC offset that applies to a timezone-aware timestamp *at that instant*.
///
/// Because the offset of a named timezone changes with daylight saving time,
/// these are per-row values, not a property of the type alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimezonePart {
    /// `timezone`: the whole UTC offset, in seconds
    Offset,
    /// `timezone_hour`: whole hours of the UTC offset
    Hour,
    /// `timezone_minute`: whole minutes of the UTC offset, excluding the hours.
    /// The sign follows the sign of the offset, so
    /// `-03:30` yields `-3` hours and `-30` minutes.
    Minute,
}

impl TimezonePart {
    fn parse(part: &str) -> Option<Self> {
        match part {
            "timezone" => Some(Self::Offset),
            "timezone_hour" => Some(Self::Hour),
            "timezone_minute" => Some(Self::Minute),
            _ => None,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Offset => "timezone",
            Self::Hour => "timezone_hour",
            Self::Minute => "timezone_minute",
        }
    }

    /// Extract this field from a UTC offset expressed in seconds.
    fn project(&self, offset_seconds: i32) -> i32 {
        match self {
            Self::Offset => offset_seconds,
            Self::Hour => offset_seconds / 3_600,
            Self::Minute => (offset_seconds % 3_600) / 60,
        }
    }
}

/// Compute a [`TimezonePart`] for every element of a timezone-aware timestamp
/// array.
///
/// Errors for any other input type, including timezone-naive timestamps, which carry no offset at
/// all.
fn timezone_part(array: &dyn Array, part: TimezonePart) -> Result<ArrayRef> {
    let Timestamp(unit, tz_opt) = array.data_type() else {
        return exec_err!(
            "Date part '{}' is only supported for timestamps with a timezone, got {}",
            part.name(),
            array.data_type()
        );
    };
    let Some(tz) = parse_tz(tz_opt.as_ref())? else {
        return exec_err!(
            "Date part '{}' is not supported for timezone-naive timestamps, got {}",
            part.name(),
            array.data_type()
        );
    };

    match unit {
        Second => timezone_part_typed::<TimestampSecondType>(array, tz, part),
        Millisecond => timezone_part_typed::<TimestampMillisecondType>(array, tz, part),
        Microsecond => timezone_part_typed::<TimestampMicrosecondType>(array, tz, part),
        Nanosecond => timezone_part_typed::<TimestampNanosecondType>(array, tz, part),
    }
}

fn timezone_part_typed<T: ArrowTimestampType>(
    array: &dyn Array,
    tz: Tz,
    part: TimezonePart,
) -> Result<ArrayRef> {
    let array = as_primitive_array::<T>(array)?;
    // `unary_opt` keeps the input nulls and additionally nulls out any value
    // that cannot be represented as a `DateTime` (out of chrono's range).
    let result: Int32Array = array.unary_opt(|value| {
        as_datetime_with_timezone::<T>(value, tz)
            .map(|dt| part.project(dt.offset().fix().local_minus_utc()))
    });
    Ok(Rc::new(result))
}

// Try to remove quote if exist, if the quote is invalid, return original string and let the downstream function handle the error
fn part_normalization(part: &str) -> &str {
    part.strip_prefix(|c| c == '\'' || c == '\"')
        .and_then(|s| s.strip_suffix(|c| c == '\'' || c == '\"'))
        .unwrap_or(part)
}

fn epoch(array: &dyn Array) -> Result<ArrayRef> {
    const SECONDS_IN_A_DAY: f64 = 86400_f64;
    // Note: Month-to-second conversion uses 30 days as an approximation.
    const DAYS_PER_MONTH: f64 = 30_f64;

    let f: Float64Array = match array.data_type() {
        Timestamp(Second, _) => as_timestamp_second_array(array)?.unary(|x| x as f64),
        Timestamp(Millisecond, _) => {
            as_timestamp_millisecond_array(array)?.unary(|x| x as f64 / 1_000_f64)
        }
        Timestamp(Microsecond, _) => {
            as_timestamp_microsecond_array(array)?.unary(|x| x as f64 / 1_000_000_f64)
        }
        Timestamp(Nanosecond, _) => {
            as_timestamp_nanosecond_array(array)?.unary(|x| x as f64 / 1_000_000_000_f64)
        }
        Date32 => as_date32_array(array)?.unary(|x| x as f64 * SECONDS_IN_A_DAY),
        Date64 => as_date64_array(array)?.unary(|x| x as f64 / 1_000_f64),
        Time32(Second) => as_time32_second_array(array)?.unary(|x| x as f64),
        Time32(Millisecond) => as_time32_millisecond_array(array)?.unary(|x| x as f64 / 1_000_f64),
        Time64(Microsecond) => {
            as_time64_microsecond_array(array)?.unary(|x| x as f64 / 1_000_000_f64)
        }
        Time64(Nanosecond) => {
            as_time64_nanosecond_array(array)?.unary(|x| x as f64 / 1_000_000_000_f64)
        }
        Interval(ArrowIntervalUnit::YearMonth) => {
            as_interval_ym_array(array)?.unary(|x| x as f64 * DAYS_PER_MONTH * SECONDS_IN_A_DAY)
        }
        Interval(ArrowIntervalUnit::DayTime) => as_interval_dt_array(array)?
            .unary(|x| x.days as f64 * SECONDS_IN_A_DAY + x.milliseconds as f64 / 1_000_f64),
        Interval(ArrowIntervalUnit::MonthDayNano) => as_interval_mdn_array(array)?.unary(|x| {
            x.months as f64 * DAYS_PER_MONTH * SECONDS_IN_A_DAY
                + x.days as f64 * SECONDS_IN_A_DAY
                + x.nanoseconds as f64 / 1_000_000_000_f64
        }),
        Duration(Second) => as_duration_second_array(array)?.unary(|x| x as f64),
        Duration(Millisecond) => {
            as_duration_millisecond_array(array)?.unary(|x| x as f64 / 1_000_f64)
        }
        Duration(Microsecond) => {
            as_duration_microsecond_array(array)?.unary(|x| x as f64 / 1_000_000_f64)
        }
        Duration(Nanosecond) => {
            as_duration_nanosecond_array(array)?.unary(|x| x as f64 / 1_000_000_000_f64)
        }
        d => return exec_err!("Cannot convert {d:?} to epoch"),
    };
    Ok(Rc::new(f))
}

/// Return the seconds of `array`, with their fraction, as a number of
/// milliseconds, microseconds or nanoseconds (`part`): the seconds of the
/// minute for timestamps, times and intervals, and the total length for
/// durations.
///
/// `nanosecond` returns Int64, because 60 seconds are 60 billion nanoseconds
/// and a duration can be up to `i64::MAX` nanoseconds long. `millisecond` and
/// `microsecond` return Int32. A duration whose length overflows the return
/// type is NULL.
fn subsecond_part(array: &dyn Array, part: DatePart) -> Result<ArrayRef> {
    let len = array.len();
    let nulls = array.nulls().cloned();
    Ok(match (array.data_type(), part) {
        // Fast path for Date32 and Date64 - no seconds
        (Date32 | Date64, DatePart::Nanosecond) => {
            Rc::new(Int64Array::new(vec![0; len].into(), nulls))
        }
        (Date32 | Date64, _) => Rc::new(Int32Array::new(vec![0; len].into(), nulls)),
        // arrow's `date_part(Nanosecond)` computes these, but returns Int32,
        // which overflows past about 2.1 seconds
        (Interval(ArrowIntervalUnit::DayTime), DatePart::Nanosecond) => Rc::new(
            as_interval_dt_array(array)?
                .unary::<_, Int64Type>(|x| (x.milliseconds % 60_000) as i64 * 1_000_000),
        ),
        (Interval(ArrowIntervalUnit::MonthDayNano), DatePart::Nanosecond) => Rc::new(
            as_interval_mdn_array(array)?.unary::<_, Int64Type>(|x| x.nanoseconds % 60_000_000_000),
        ),
        // arrow's cast returns NULL on overflow, like its `date_part`, and
        // reinterprets `Duration(Nanosecond)` as Int64 without copying
        (Duration(_), DatePart::Nanosecond) => {
            cast(&cast(array, &Duration(Nanosecond))?, &DataType::Int64)?
        }
        // arrow's sub-second parts of intervals and durations already include
        // the whole seconds, and it rejects them for `Interval(YearMonth)`
        (Interval(_) | Duration(_), _) => date_part(array, part)?,
        (_, DatePart::Millisecond) => {
            seconds_with_fraction::<Int32Type, MILLISECONDS>(array, part)?
        }
        (_, DatePart::Microsecond) => {
            seconds_with_fraction::<Int32Type, MICROSECONDS>(array, part)?
        }
        (_, DatePart::Nanosecond) => seconds_with_fraction::<Int64Type, NANOSECONDS>(array, part)?,
        (_, part) => return internal_err!("{part} is not a sub-second part"),
    })
}

/// Return the seconds of the minute of timestamps (in their timezone) and
/// times, with their fraction, in units of `1 / PER_SECOND` seconds.
fn seconds_with_fraction<O, const PER_SECOND: i64>(
    array: &dyn Array,
    part: DatePart,
) -> Result<ArrayRef>
where
    O: ArrowPrimitiveType,
    i64: AsPrimitive<O::Native>,
{
    Ok(match array.data_type() {
        Timestamp(unit, tz) => {
            let tz = parse_tz(tz.as_ref())?;
            match unit {
                Second => timestamp_seconds_with_fraction::<TimestampSecondType, O, PER_SECOND>(
                    array,
                    tz,
                    timestamp_s_to_datetime,
                )?,
                Millisecond => timestamp_seconds_with_fraction::<
                    TimestampMillisecondType,
                    O,
                    PER_SECOND,
                >(array, tz, timestamp_ms_to_datetime)?,
                Microsecond => timestamp_seconds_with_fraction::<
                    TimestampMicrosecondType,
                    O,
                    PER_SECOND,
                >(array, tz, timestamp_us_to_datetime)?,
                Nanosecond => timestamp_seconds_with_fraction::<
                    TimestampNanosecondType,
                    O,
                    PER_SECOND,
                >(array, tz, timestamp_ns_to_datetime)?,
            }
        }
        Time32(Second) => time_seconds_with_fraction::<Time32SecondType, O, 1, PER_SECOND>(array)?,
        Time32(Millisecond) => {
            time_seconds_with_fraction::<Time32MillisecondType, O, MILLISECONDS, PER_SECOND>(array)?
        }
        Time64(Microsecond) => {
            time_seconds_with_fraction::<Time64MicrosecondType, O, MICROSECONDS, PER_SECOND>(array)?
        }
        Time64(Nanosecond) => {
            time_seconds_with_fraction::<Time64NanosecondType, O, NANOSECONDS, PER_SECOND>(array)?
        }
        other => return internal_err!("{part} does not support {other}"),
    })
}

fn timestamp_seconds_with_fraction<T, O, const PER_SECOND: i64>(
    array: &dyn Array,
    tz: Option<Tz>,
    // arrow's converter for `T`, as its `date_part` uses. The generic
    // `as_datetime::<T>` measured about 1.5x slower.
    to_datetime: impl Fn(i64) -> Option<NaiveDateTime>,
) -> Result<ArrayRef>
where
    T: ArrowTimestampType,
    O: ArrowPrimitiveType,
    i64: AsPrimitive<O::Native>,
{
    let array = as_primitive_array::<T>(array)?;
    // One chrono conversion per row, where arrow's `date_part` needs one each
    // for the seconds and the fraction. `unary_opt` keeps the input nulls and additionally nulls out any value
    // that cannot be represented as a `DateTime` (out of chrono's range).
    let r: PrimitiveArray<O> = match tz {
        Some(tz) => array.unary_opt(|v| {
            to_datetime(v).map(|naive| {
                seconds_of_minute::<O, PER_SECOND>(
                    &Utc.from_utc_datetime(&naive).with_timezone(&tz),
                )
            })
        }),
        None => array
            .unary_opt(|v| to_datetime(v).map(|naive| seconds_of_minute::<O, PER_SECOND>(&naive))),
    };
    Ok(Rc::new(r))
}

/// The seconds of the minute of `t`, with their fraction, in units of
/// `1 / PER_SECOND` seconds
fn seconds_of_minute<O: ArrowPrimitiveType, const PER_SECOND: i64>(t: &impl Timelike) -> O::Native
where
    i64: AsPrimitive<O::Native>,
{
    // At most 60 seconds, which fits in Int32 for milliseconds and
    // microseconds, so the narrowing `as_` never truncates
    (t.second() as i64 * PER_SECOND + t.nanosecond() as i64 / (NANOSECONDS / PER_SECOND)).as_()
}

/// Like [`timestamp_seconds_with_fraction`] for times, which count
/// `1 / UNITS_PER_SECOND` seconds since midnight.
fn time_seconds_with_fraction<T, O, const UNITS_PER_SECOND: i64, const PER_SECOND: i64>(
    array: &dyn Array,
) -> Result<ArrayRef>
where
    T: ArrowPrimitiveType,
    T::Native: AsPrimitive<i64>,
    O: ArrowPrimitiveType,
    i64: AsPrimitive<O::Native>,
{
    let array = as_primitive_array::<T>(array)?;
    // Values outside one day are NULL, as in arrow's `date_part`.
    let r: PrimitiveArray<O> = array.unary_opt(|v| {
        let v: i64 = v.as_();
        (0..SECONDS_IN_DAY * UNITS_PER_SECOND).contains(&v).then(|| {
            let v = v % (60 * UNITS_PER_SECOND);
            if PER_SECOND >= UNITS_PER_SECOND {
                v * (PER_SECOND / UNITS_PER_SECOND)
            } else {
                v / (UNITS_PER_SECOND / PER_SECOND)
            }
            .as_()
        })
    });
    Ok(Rc::new(r))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::DatePartFunc;
    use teseladb_columns::array::{
        Array, Int32Array, TimestampMicrosecondArray, TimestampMillisecondArray,
        TimestampNanosecondArray, TimestampSecondArray,
    };
    use teseladb_columns::compute::kernels::cast_utils::string_to_timestamp_nanos;
    use teseladb_columns::datatypes::{DataType, Field, FieldRef, TimeUnit};
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::common::cast::as_int32_array;
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::{
        ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDFImpl,
    };

    /// Invoke `date_part(part, value)` with a single (already typed) argument.
    fn invoke_date_part(
        part: &str,
        value: ColumnarValue,
        number_rows: usize,
    ) -> teseladb_sqlplan::common::Result<ColumnarValue> {
        let value_field: FieldRef = Field::new("b", value.data_type(), true).into();
        let args = ScalarFunctionArgs {
            args: vec![ColumnarValue::Scalar(ScalarValue::from(part)), value],
            arg_fields: vec![Field::new("a", DataType::Utf8, false).into(), value_field],
            number_rows,
            return_field: Field::new("f", DataType::Int32, true).into(),
            config_options: Rc::new(ConfigOptions::default()),
        };
        DatePartFunc::new().invoke_with_args(args)
    }

    fn ts_nanos(s: &str) -> i64 {
        string_to_timestamp_nanos(s).unwrap()
    }

    /// `date_part(part, <ts with tz>)` over a single-element array.
    fn tz_part(part: &str, tz: &str, utc_instant: &str) -> Option<i32> {
        let array =
            TimestampNanosecondArray::from(vec![Some(ts_nanos(utc_instant))]).with_timezone(tz);
        let result = invoke_date_part(part, ColumnarValue::Array(Rc::new(array)), 1)
            .unwrap()
            .to_array(1)
            .unwrap();
        assert_eq!(result.data_type(), &DataType::Int32);
        let result = as_int32_array(&result).unwrap();
        result.is_valid(0).then(|| result.value(0))
    }

    #[test]
    fn timezone_parts_match_the_standard() {
        // (timezone, UTC instant, offset seconds, offset hours, offset minutes)
        let cases = [
            // Fixed offsets carried directly by the Arrow type
            ("+05:30", "2024-07-01T12:00:00Z", 19_800, 5, 30),
            ("-03:30", "2024-07-01T12:00:00Z", -12_600, -3, -30),
            ("+00:00", "2024-07-01T12:00:00Z", 0, 0, 0),
            ("UTC", "2024-07-01T12:00:00Z", 0, 0, 0),
            // Named timezone, standard time vs daylight saving time
            ("Europe/Brussels", "2024-01-01T12:00:00Z", 3_600, 1, 0),
            ("Europe/Brussels", "2024-07-01T12:00:00Z", 7_200, 2, 0),
            ("America/Denver", "2024-01-01T12:00:00Z", -25_200, -7, 0),
            ("America/Denver", "2024-07-01T12:00:00Z", -21_600, -6, 0),
            // 45 minute offsets (southern hemisphere: January is DST)
            ("Pacific/Chatham", "2024-01-01T12:00:00Z", 49_500, 13, 45),
            ("Pacific/Chatham", "2024-07-01T12:00:00Z", 45_900, 12, 45),
            // Negative offsets keep the sign on both hour and minute
            ("America/St_Johns", "2024-01-01T12:00:00Z", -12_600, -3, -30),
            ("America/St_Johns", "2024-07-01T12:00:00Z", -9_000, -2, -30),
            ("Pacific/Marquesas", "2024-07-01T12:00:00Z", -34_200, -9, -30),
            ("Asia/Kolkata", "2024-07-01T12:00:00Z", 19_800, 5, 30),
            // A sub-hour offset: the hour part is zero and so cannot show the sign, while the
            // minute part still carries it. 17 gives -2588 / 0 / -43 for this instant.
            ("Africa/Monrovia", "1900-01-01T12:00:00Z", -2_588, 0, -43),
            ("Asia/Kathmandu", "2024-07-01T12:00:00Z", 20_700, 5, 45),
        ];

        for (tz, instant, secs, hours, minutes) in cases {
            assert_eq!(
                tz_part("timezone", tz, instant),
                Some(secs),
                "timezone for {tz} at {instant}"
            );
            assert_eq!(
                tz_part("timezone_hour", tz, instant),
                Some(hours),
                "timezone_hour for {tz} at {instant}"
            );
            assert_eq!(
                tz_part("timezone_minute", tz, instant),
                Some(minutes),
                "timezone_minute for {tz} at {instant}"
            );
        }
    }

    #[test]
    fn timezone_parts_are_case_insensitive() {
        assert_eq!(tz_part("TIMEZONE", "Europe/Brussels", "2024-07-01T12:00:00Z"), Some(7_200));
        // The spelling produced by `EXTRACT(TIMEZONE_HOUR FROM ..)`
        assert_eq!(tz_part("TIMEZONE_HOUR", "Asia/Kolkata", "2024-07-01T12:00:00Z"), Some(5));
        assert_eq!(tz_part("Timezone_Minute", "Asia/Kolkata", "2024-07-01T12:00:00Z"), Some(30));
    }

    #[test]
    fn timezone_parts_over_array_with_dst_transition_and_nulls() {
        // Two instants either side of the Brussels DST switch, plus a null
        let array = TimestampNanosecondArray::from(vec![
            Some(ts_nanos("2024-01-15T00:00:00Z")),
            Some(ts_nanos("2024-07-15T00:00:00Z")),
            None,
            Some(ts_nanos("2024-11-15T00:00:00Z")),
        ])
        .with_timezone("Europe/Brussels");

        let result = invoke_date_part("timezone", ColumnarValue::Array(Rc::new(array.clone())), 4)
            .unwrap()
            .to_array(4)
            .unwrap();
        assert_eq!(
            as_int32_array(&result).unwrap(),
            &Int32Array::from(vec![Some(3_600), Some(7_200), None, Some(3_600)])
        );

        let result = invoke_date_part("timezone_hour", ColumnarValue::Array(Rc::new(array)), 4)
            .unwrap()
            .to_array(4)
            .unwrap();
        assert_eq!(
            as_int32_array(&result).unwrap(),
            &Int32Array::from(vec![Some(1), Some(2), None, Some(1)])
        );
    }

    #[test]
    fn timezone_parts_for_all_time_units() {
        // 2024-07-01T12:00:00Z in Kolkata (+05:30) regardless of precision
        let second = TimestampSecondArray::from(vec![1_719_835_200]).with_timezone("Asia/Kolkata");
        let milli =
            TimestampMillisecondArray::from(vec![1_719_835_200_000]).with_timezone("Asia/Kolkata");
        let micro = TimestampMicrosecondArray::from(vec![1_719_835_200_000_000])
            .with_timezone("Asia/Kolkata");
        let nano = TimestampNanosecondArray::from(vec![1_719_835_200_000_000_000])
            .with_timezone("Asia/Kolkata");

        for array in
            [Rc::new(second) as Rc<dyn Array>, Rc::new(milli), Rc::new(micro), Rc::new(nano)]
        {
            let dt = array.data_type().clone();
            let result = invoke_date_part("timezone", ColumnarValue::Array(array), 1)
                .unwrap()
                .to_array(1)
                .unwrap();
            assert_eq!(
                as_int32_array(&result).unwrap(),
                &Int32Array::from(vec![19_800]),
                "unexpected offset for {dt}"
            );
        }
    }

    #[test]
    fn timezone_parts_on_scalar_input() {
        let scalar = ColumnarValue::Scalar(ScalarValue::TimestampNanosecond(
            Some(ts_nanos("2024-07-01T12:00:00Z")),
            Some("Europe/Brussels".into()),
        ));
        let ColumnarValue::Scalar(result) = invoke_date_part("timezone", scalar, 1).unwrap() else {
            panic!("expected a scalar result for a scalar input");
        };
        assert_eq!(result, ScalarValue::Int32(Some(7_200)));
    }

    #[test]
    fn timezone_parts_on_null_input() {
        for part in ["timezone", "timezone_hour", "timezone_minute"] {
            let scalar = ColumnarValue::Scalar(ScalarValue::TimestampNanosecond(
                None,
                Some("Europe/Brussels".into()),
            ));
            let ColumnarValue::Scalar(result) = invoke_date_part(part, scalar, 1).unwrap() else {
                panic!("expected a scalar result for a scalar input");
            };
            assert_eq!(result, ScalarValue::Int32(None));
        }
    }

    #[test]
    fn timezone_parts_reject_timezone_naive_timestamps() {
        for part in ["timezone", "timezone_hour", "timezone_minute"] {
            let scalar = ColumnarValue::Scalar(ScalarValue::TimestampNanosecond(
                Some(ts_nanos("2024-07-01T12:00:00Z")),
                None,
            ));
            let err = invoke_date_part(part, scalar, 1).unwrap_err().to_string();
            assert!(
                err.contains(&format!(
                    "Date part '{part}' is not supported for timezone-naive timestamps"
                )),
                "unexpected error for {part}: {err}"
            );
        }
    }

    #[test]
    fn timezone_parts_reject_non_timestamp_input() {
        let scalar = ColumnarValue::Scalar(ScalarValue::Date32(Some(19_875)));
        let err = invoke_date_part("timezone", scalar, 1).unwrap_err().to_string();
        assert!(
            err.contains("Date part 'timezone' is only supported for timestamps with a timezone"),
            "unexpected error: {err}"
        );
    }

    /// An Arrow timestamp type can carry any string as its timezone, because
    /// nothing validates it at construction time. SQL cannot produce such an
    /// array, but an externally built Arrow schema can, so the invalid value
    /// must surface as an execution error that names the offending timezone.
    #[test]
    fn timezone_parts_reject_invalid_arrow_timezone() {
        for part in ["timezone", "timezone_hour", "timezone_minute"] {
            let array =
                TimestampNanosecondArray::from(vec![Some(ts_nanos("2024-07-01T12:00:00Z"))])
                    .with_timezone("Not/A_Timezone");

            let err = invoke_date_part(part, ColumnarValue::Array(Rc::new(array)), 1)
                .unwrap_err()
                .to_string();

            assert!(
                err.contains("Execution error"),
                "expected an execution error for {part}: {err}"
            );
            assert!(
                err.contains("Not/A_Timezone"),
                "error for {part} must name the offending timezone: {err}"
            );
            assert!(
                err.contains("failed on timezone"),
                "error for {part} must keep the parse context: {err}"
            );
        }
    }

    #[test]
    fn timezone_parts_return_int32() {
        let arg_fields: Vec<FieldRef> = vec![
            Field::new("a", DataType::Utf8, false).into(),
            Field::new(
                "b",
                DataType::Timestamp(TimeUnit::Nanosecond, Some("Europe/Brussels".into())),
                true,
            )
            .into(),
        ];
        for part in ["timezone", "timezone_hour", "timezone_minute"] {
            let part = ScalarValue::from(part);
            let field = DatePartFunc::new()
                .return_field_from_args(ReturnFieldArgs {
                    arg_fields: &arg_fields,
                    scalar_arguments: &[Some(&part), None],
                })
                .unwrap();
            assert_eq!(field.data_type(), &DataType::Int32);
            assert!(field.is_nullable());
        }
    }

    fn scalar_of(value: ColumnarValue) -> ScalarValue {
        let ColumnarValue::Scalar(value) = value else { panic!("a scalar for a scalar input") };
        value
    }

    #[test]
    fn the_epoch_of_seconds_and_microseconds_and_the_milliseconds_of_a_zoned_instant() {
        let seconds = ColumnarValue::Scalar(ScalarValue::TimestampSecond(Some(90), None));
        assert_eq!(
            scalar_of(invoke_date_part("epoch", seconds, 1).unwrap()),
            ScalarValue::Float64(Some(90.0))
        );
        let micros =
            ColumnarValue::Scalar(ScalarValue::TimestampMicrosecond(Some(1_500_000), None));
        assert_eq!(
            scalar_of(invoke_date_part("epoch", micros, 1).unwrap()),
            ScalarValue::Float64(Some(1.5))
        );
        // 00:01:01.250 UTC is second 1.250 of its minute in a zone of whole hours.
        let zoned = ColumnarValue::Scalar(ScalarValue::TimestampMillisecond(
            Some(61_250),
            Some("+01:00".into()),
        ));
        assert_eq!(
            scalar_of(invoke_date_part("millisecond", zoned, 1).unwrap()),
            ScalarValue::Int32(Some(1_250))
        );
    }

    fn invoke_with_part(part: ScalarValue) -> teseladb_sqlplan::common::Result<ColumnarValue> {
        let value = ColumnarValue::Scalar(ScalarValue::Date32(Some(0)));
        DatePartFunc::new().invoke_with_args(ScalarFunctionArgs {
            args: vec![ColumnarValue::Scalar(part), value],
            arg_fields: vec![
                Field::new("a", DataType::Utf8View, false).into(),
                Field::new("b", DataType::Date32, true).into(),
            ],
            number_rows: 1,
            return_field: Field::new("f", DataType::Int32, true).into(),
            config_options: Rc::new(ConfigOptions::default()),
        })
    }

    #[test]
    fn the_part_is_a_text_or_a_text_view_given_once() {
        let year = invoke_with_part(ScalarValue::Utf8View(Some("year".to_string()))).unwrap();
        assert_eq!(scalar_of(year), ScalarValue::Int32(Some(1970)));
        let error = invoke_with_part(ScalarValue::LargeUtf8(Some("year".to_string())))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("First argument of `DATE_PART` must be non-null scalar Utf8"),
            "{error}"
        );

        let arg_fields: Vec<FieldRef> = vec![
            Field::new("a", DataType::Utf8, false).into(),
            Field::new("b", DataType::Date32, true).into(),
        ];
        let empty = ScalarValue::from("");
        let error = DatePartFunc::new()
            .return_field_from_args(ReturnFieldArgs {
                arg_fields: &arg_fields,
                scalar_arguments: &[Some(&empty), None],
            })
            .unwrap_err()
            .to_string();
        assert!(error.contains("date_part requires non-empty constant string"), "{error}");
    }

    #[test]
    fn the_preimage_of_a_year_needs_a_literal_year_within_the_calendar_and_the_type() {
        use teseladb_sqlplan::expr::Expr;
        use teseladb_sqlplan::expr::preimage::PreimageResult;
        use teseladb_sqlplan::expr::simplify::SimplifyContext;

        let function = DatePartFunc::new();
        let info = SimplifyContext::default();
        let instant = Expr::Literal(ScalarValue::TimestampNanosecond(Some(0), None), None);
        let args = [Expr::Literal(ScalarValue::from("year"), None), instant.clone()];
        let year = |value: i32| Expr::Literal(ScalarValue::Int32(Some(value)), None);
        // A year that is not a literal, past the calendar, at its last year, or past nanosecond timestamps.
        for literal in [instant, year(300_000), year(262_142), year(3_000)] {
            let found = function.preimage(&args, &literal, &info).unwrap();
            assert!(matches!(found, PreimageResult::None), "{literal}");
        }
        let found = function.preimage(&args, &year(2_000), &info).unwrap();
        assert!(matches!(found, PreimageResult::Range { .. }));
    }
}
