// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use std::sync::LazyLock;

use teseladb_columns::array::timezone::Tz;
use teseladb_columns::array::{
    Array, ArrowPrimitiveType, AsArray, GenericStringArray, PrimitiveArray, StringArrayType,
    StringViewArray,
};
use teseladb_columns::buffer::ArrowNativeType;
use teseladb_columns::compute::DecimalCast;
use teseladb_columns::compute::kernels::cast_utils::string_to_datetime;
use teseladb_columns::datatypes::{DataType, TimeUnit};
use teseladb_columns::time::LocalResult::Single;
use teseladb_columns::time::format::{Parsed, StrftimeItems, parse};
use teseladb_columns::time::{DateTime, TimeZone, Utc};
use teseladb_sqlplan::common::cast::as_generic_string_array;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::{exec_err, exec_error, internal_err, internal_error};

/// Error message if nanosecond conversion request beyond supported interval
const ERR_NANOSECONDS_NOT_SUPPORTED: &str = "The dates that can be represented as nanoseconds have to be between 1677-09-21T00:12:44.0 and 2262-04-11T23:47:16.854775804";

static UTC: LazyLock<Tz> = LazyLock::new(|| "UTC".parse().expect("UTC is always valid"));

/// Converts a string representation of a date‑time into a timestamp expressed in
/// nanoseconds since the Unix epoch.
///
/// This helper is a thin wrapper around the more general `string_to_datetime`
/// function. It accepts an optional `timezone` which, if `None`, defaults to
/// Coordinated Universal Time (UTC). The string `s` must contain a valid
/// date‑time format that can be parsed by the underlying chrono parser.
///
/// # Return Value
///
/// * `Ok(i64)` – The number of nanoseconds since `1970‑01‑01T00:00:00Z`.
/// * `Err(SqlError)` – If the string cannot be parsed, the parsed
///   value is out of range (between 1677-09-21T00:12:44.0 and 2262-04-11T23:47:16.854775804)
///   or the parsed value does not correspond to an unambiguous time.
pub(crate) fn string_to_timestamp_nanos_with_timezone(
    timezone: Option<&Tz>,
    s: &str,
) -> Result<i64> {
    let tz = timezone.unwrap_or(&UTC);
    let dt = string_to_datetime(tz, s)?;
    let parsed =
        dt.timestamp_nanos_opt().ok_or_else(|| exec_error!("{ERR_NANOSECONDS_NOT_SUPPORTED}"))?;

    Ok(parsed)
}

/// Checks that all the arguments from the second are of type [Utf8], [LargeUtf8] or [Utf8View]
///
/// [Utf8]: DataType::Utf8
/// [LargeUtf8]: DataType::LargeUtf8
/// [Utf8View]: DataType::Utf8View
pub(crate) fn validate_data_types(args: &[ColumnarValue], name: &str) -> Result<()> {
    for (idx, a) in args.iter().skip(1).enumerate() {
        match a.data_type() {
            DataType::Utf8View | DataType::LargeUtf8 | DataType::Utf8 => {
                // all good
            }
            _ => {
                return exec_err!(
                    "{name} function unsupported data type at index {}: {}",
                    idx + 1,
                    a.data_type()
                );
            }
        }
    }

    Ok(())
}

/// Accepts a string and parses it using the [`teseladb_columns::time::format::strftime`] specifiers
/// relative to the provided `timezone`
///
/// If a timestamp is ambiguous, for example as a result of daylight-savings time, an error
/// will be returned
///
/// Note that parsing [IANA timezones] is not supported yet in chrono - <https://github.com/chronotope/chrono/issues/38>
/// and this implementation only supports named timezones at the end of the string preceded by a space.
///
/// [`teseladb_columns::time::format::strftime`]: https://docs.rs/chrono/latest/chrono/format/strftime/index.html
/// [IANA timezones]: https://www.iana.org/time-zones
pub(crate) fn string_to_datetime_formatted<T: TimeZone>(
    timezone: &T,
    s: &str,
    format: &str,
) -> Result<DateTime<T>, SqlError> {
    let err = |err_ctx: &str| {
        exec_error!("Error parsing timestamp from '{s}' using format '{format}': {err_ctx}")
    };

    let mut datetime_str = s;
    let mut format = format;

    // Manually handle the most common case of a named timezone at the end of the timestamp.
    // Note that %+ handles 'Z' at the end of the string without a space. This code doesn't
    // handle named timezones with no preceding space since that would require writing a
    // custom parser (or switching to Jiff)
    let tz: Option<teseladb_columns::array::timezone::Tz> = if format.trim_end().ends_with(" %Z") {
        // grab the string after the last space as the named timezone
        if let Some((dt_str, timezone_name)) = datetime_str.trim_end().rsplit_once(' ') {
            datetime_str = dt_str;

            // attempt to parse the timezone name: a name of the time zone database, not an offset
            if teseladb_tz::Zone::named(timezone_name).is_none() {
                return Err(err(&format!("'{timezone_name}' is not a valid timezone")));
            }
            let tz = timezone_name
                .parse::<teseladb_columns::array::timezone::Tz>()
                .map_err(|error| err(&error.to_string()))?;

            // successfully parsed the timezone name, remove the ' %Z' from the format
            format = &format[..format.len() - 3];

            Some(tz)
        } else {
            None
        }
    } else if format.contains("%Z") {
        return Err(err(
            "'%Z' is only supported at the end of the format string preceded by a space",
        ));
    } else {
        None
    };

    let mut parsed = Parsed::new();
    parse(&mut parsed, datetime_str, StrftimeItems::new(format))
        .map_err(|e| err(&e.to_string()))?;

    let dt = match tz {
        Some(tz) => {
            // A timezone was manually parsed out, convert it to a fixed offset
            match parsed.to_datetime_with_timezone(&tz) {
                Ok(dt) => Ok(dt.fixed_offset()),
                Err(e) => Err(e),
            }
        }
        // default to parse the string assuming it has a timezone
        None => parsed.to_datetime(),
    };

    if let Err(e) = &dt {
        // no timezone or other failure, try without a timezone
        let ndt = parsed
            .to_naive_datetime_with_offset(0)
            .or_else(|_| parsed.to_naive_date().map(|nd| nd.into()));
        if let Err(e) = &ndt {
            return Err(err(&e.to_string()));
        }

        if let Single(e) = &timezone.from_local_datetime(&ndt.unwrap()) {
            Ok(e.to_owned())
        } else {
            Err(err(&e.to_string()))
        }
    } else {
        Ok(dt.unwrap().with_timezone(timezone))
    }
}

/// Accepts a string with a `chrono` format and converts it to a
/// nanosecond precision timestamp relative to the provided `timezone`.
///
/// See [`teseladb_columns::time::format::strftime`] for the full set of supported formats.
///
/// Internally, this function uses the `chrono` library for the
/// datetime parsing
///
/// ## Timestamp Precision
///
/// Function uses the maximum precision timestamps supported by
/// Arrow (nanoseconds stored as a 64-bit integer) timestamps. This
/// means the range of dates that timestamps can represent is ~1677 AD
/// to 2262 AM
///
/// ## Timezone / Offset Handling
///
/// Numerical values of timestamps are stored compared to offset UTC.
///
/// Any timestamp in the formatting string is handled according to the rules
/// defined by `chrono`.
///
/// [`teseladb_columns::time::format::strftime`]: https://docs.rs/chrono/latest/chrono/format/strftime/index.html
#[inline]
pub(crate) fn string_to_timestamp_nanos_formatted_with_timezone(
    timezone: Option<&Tz>,
    s: &str,
    format: &str,
) -> Result<i64, SqlError> {
    let dt = string_to_datetime_formatted(timezone.unwrap_or(&UTC), s, format)?;
    let parsed =
        dt.timestamp_nanos_opt().ok_or_else(|| exec_error!("{ERR_NANOSECONDS_NOT_SUPPORTED}"))?;

    Ok(parsed)
}

/// Accepts a string with a `chrono` format and converts it to a
/// millisecond precision timestamp relative to the provided `timezone`.
///
/// See [`teseladb_columns::time::format::strftime`] for the full set of supported formats.
///
/// Internally, this function uses the `chrono` library for the
/// datetime parsing
///
/// ## Timezone / Offset Handling
///
/// Numerical values of timestamps are stored compared to offset UTC.
///
/// Any timestamp in the formatting string is handled according to the rules
/// defined by `chrono`.
///
/// [`teseladb_columns::time::format::strftime`]: https://docs.rs/chrono/latest/chrono/format/strftime/index.html
#[inline]
pub(crate) fn string_to_timestamp_millis_formatted(s: &str, format: &str) -> Result<i64> {
    Ok(string_to_datetime_formatted(&Utc, s, format)?.naive_utc().and_utc().timestamp_millis())
}

pub(crate) fn handle<O, F>(
    args: &[ColumnarValue],
    op: F,
    name: &str,
    dt: &DataType,
) -> Result<ColumnarValue>
where
    O: ArrowPrimitiveType,
    F: Fn(&str) -> Result<O::Native>,
{
    match &args[0] {
        ColumnarValue::Array(a) => {
            let result: PrimitiveArray<O> = match a.data_type() {
                DataType::Utf8View => {
                    let strings = a.as_string_view();
                    unary_string_to_primitive_function(&strings, op)?
                }
                DataType::LargeUtf8 => {
                    let strings = a.as_string::<i64>();
                    unary_string_to_primitive_function(&strings, op)?
                }
                DataType::Utf8 => {
                    let strings = a.as_string::<i32>();
                    unary_string_to_primitive_function(&strings, op)?
                }
                other => {
                    return exec_err!("Unsupported data type {other:?} for function {name}");
                }
            };
            Ok(ColumnarValue::Array(Rc::new(with_return_type(result, dt)?)))
        }
        ColumnarValue::Scalar(scalar) => match scalar.try_as_str() {
            Some(a) => {
                let result = a.as_ref().map(|x| op(x)).transpose()?.and_then(|v| v.to_i64());
                let s = scalar_value(dt, result)?;
                Ok(ColumnarValue::Scalar(s))
            }
            _ => exec_err!("Unsupported data type {scalar:?} for function {name}"),
        },
    }
}

// Given a function that maps a `&str`, `&str` to an arrow native type,
// returns a `ColumnarValue` where the function is applied to either a `ArrayRef` or `ScalarValue`
// depending on the `args`'s variant.
pub(crate) fn handle_multiple<O, F, M>(
    args: &[ColumnarValue],
    op: F,
    op2: M,
    name: &str,
    dt: &DataType,
) -> Result<ColumnarValue>
where
    O: ArrowPrimitiveType,
    F: Fn(&str, &str) -> Result<O::Native>,
    M: Fn(O::Native) -> O::Native,
{
    match &args[0] {
        ColumnarValue::Array(a) => match a.data_type() {
            DataType::Utf8View | DataType::LargeUtf8 | DataType::Utf8 => {
                // validate the column types
                for (pos, arg) in args.iter().enumerate() {
                    match arg {
                        ColumnarValue::Array(arg) => match arg.data_type() {
                            DataType::Utf8View | DataType::LargeUtf8 | DataType::Utf8 => {
                                // all good
                            }
                            other => {
                                return exec_err!(
                                    "Unsupported data type {other:?} for function {name}, arg # {pos}"
                                );
                            }
                        },
                        ColumnarValue::Scalar(arg) => {
                            match arg.data_type() {
                                DataType::Utf8View | DataType::LargeUtf8 | DataType::Utf8 => {
                                    // all good
                                }
                                other => {
                                    return exec_err!(
                                        "Unsupported data type {other:?} for function {name}, arg # {pos}"
                                    );
                                }
                            }
                        }
                    }
                }

                let result = strings_to_primitive_function::<O, _, _>(args, op, op2, name)?;
                Ok(ColumnarValue::Array(Rc::new(with_return_type(result, dt)?)))
            }
            other => {
                exec_err!("Unsupported data type {other:?} for function {name}")
            }
        },
        // if the first argument is a scalar utf8 all arguments are expected to be scalar utf8
        ColumnarValue::Scalar(scalar) => match scalar.try_as_str() {
            Some(a) => {
                let Some(a) = a.as_ref() else {
                    return Ok(ColumnarValue::Scalar(scalar_value(dt, None)?));
                };

                let mut ret = None;

                for (pos, v) in args.iter().enumerate().skip(1) {
                    let ColumnarValue::Scalar(
                        ScalarValue::Utf8View(x) | ScalarValue::LargeUtf8(x) | ScalarValue::Utf8(x),
                    ) = v
                    else {
                        return exec_err!(
                            "Unsupported data type {v:?} for function {name}, arg # {pos}"
                        );
                    };

                    if let Some(s) = x {
                        match op(a, s.as_str()) {
                            Ok(r) => {
                                let result = op2(r).to_i64();
                                let s = scalar_value(dt, result)?;
                                ret = Some(Ok(ColumnarValue::Scalar(s)));
                                break;
                            }
                            Err(e) => ret = Some(Err(e)),
                        }
                    }
                }

                match ret {
                    Some(ret) => ret,
                    None => Ok(ColumnarValue::Scalar(scalar_value(dt, None)?)),
                }
            }
            other => {
                exec_err!("Unsupported data type {other:?} for function {name}")
            }
        },
    }
}

/// given a function `op` that maps `&str`, `&str` to the first successful Result
/// of an arrow native type, returns a `PrimitiveArray` after the application of the
/// function to `args` and the subsequence application of the `op2` function to any
/// successful result. This function calls the `op` function with the first and second
/// argument and if not successful continues with first and third, first and fourth,
/// etc until the result was successful or no more arguments are present.
/// # Errors
/// This function errors iff:
/// * the number of arguments is not > 1 or
/// * the function `op` errors for all input
pub(crate) fn strings_to_primitive_function<O, F, F2>(
    args: &[ColumnarValue],
    op: F,
    op2: F2,
    name: &str,
) -> Result<PrimitiveArray<O>>
where
    O: ArrowPrimitiveType,
    F: Fn(&str, &str) -> Result<O::Native>,
    F2: Fn(O::Native) -> O::Native,
{
    if args.len() < 2 {
        return exec_err!(
            "{:?} args were supplied but {} takes 2 or more arguments",
            args.len(),
            name
        );
    }

    match &args[0] {
        ColumnarValue::Array(a) => match a.data_type() {
            DataType::Utf8View => {
                let string_array = a.as_string_view();
                handle_array_op::<O, &StringViewArray, F, F2>(&string_array, &args[1..], op, op2)
            }
            DataType::LargeUtf8 => {
                let string_array = as_generic_string_array::<i64>(&a)?;
                handle_array_op::<O, &GenericStringArray<i64>, F, F2>(
                    &string_array,
                    &args[1..],
                    op,
                    op2,
                )
            }
            DataType::Utf8 => {
                let string_array = as_generic_string_array::<i32>(&a)?;
                handle_array_op::<O, &GenericStringArray<i32>, F, F2>(
                    &string_array,
                    &args[1..],
                    op,
                    op2,
                )
            }
            other => exec_err!(
                "Unsupported data type {other:?} for function substr,\
                    expected Utf8View, Utf8 or LargeUtf8."
            ),
        },
        other => exec_err!("Received {} data type, expected only array", other.data_type()),
    }
}

fn handle_array_op<'a, O, V, F, F2>(
    first: &V,
    args: &[ColumnarValue],
    op: F,
    op2: F2,
) -> Result<PrimitiveArray<O>>
where
    V: StringArrayType<'a>,
    O: ArrowPrimitiveType,
    F: Fn(&str, &str) -> Result<O::Native>,
    F2: Fn(O::Native) -> O::Native,
{
    first
        .iter()
        .enumerate()
        .map(|(pos, x)| {
            let mut val = None;
            if let Some(x) = x {
                for arg in args {
                    let v = match arg {
                        ColumnarValue::Array(a) => {
                            if a.is_null(pos) {
                                continue;
                            }
                            match a.data_type() {
                                DataType::Utf8View => Ok(a.as_string_view().value(pos)),
                                DataType::LargeUtf8 => Ok(a.as_string::<i64>().value(pos)),
                                DataType::Utf8 => Ok(a.as_string::<i32>().value(pos)),
                                other => {
                                    exec_err!("Unexpected type encountered '{other}'")
                                }
                            }
                        }
                        ColumnarValue::Scalar(s) => match s.try_as_str() {
                            Some(Some(v)) => Ok(v),
                            Some(None) => continue, // null string
                            None => exec_err!("Unexpected scalar type encountered '{s}'"),
                        },
                    }?;

                    let r = op(x, v);
                    if let Ok(inner) = r {
                        val = Some(Ok(op2(inner)));
                        break;
                    } else {
                        val = Some(r);
                    }
                }
            }

            val.transpose()
        })
        .collect()
}

/// given a function `op` that maps a `&str` to a Result of an arrow native type,
/// returns a `PrimitiveArray` after the application
/// of the function to `args[0]`.
/// # Errors
/// This function errors iff:
/// * the number of arguments is not 1 or
/// * the function `op` errors
fn unary_string_to_primitive_function<'a, StringArrType, O, F>(
    array: &StringArrType,
    op: F,
) -> Result<PrimitiveArray<O>>
where
    StringArrType: StringArrayType<'a>,
    O: ArrowPrimitiveType,
    F: Fn(&'a str) -> Result<O::Native>,
{
    // first map is the iterator, second is for the `Option<_>`
    array.iter().map(|x| x.map(&op).transpose()).collect()
}

/// Re-annotates `array` with the return type `dt` declared by the calling
/// function.
///
/// The parsing kernels build the array from `O::DATA_TYPE`, which for timestamps
/// carries no timezone. `dt` is what the function advertised in `return_type`,
/// so it may additionally carry the execution timezone; without this the array
/// and the schema disagree and execution fails when the column is materialized.
fn with_return_type<O: ArrowPrimitiveType>(
    array: PrimitiveArray<O>,
    dt: &DataType,
) -> Result<PrimitiveArray<O>> {
    let from = array.data_type().clone();
    match (&from, dt) {
        // Only the timezone may differ, which `with_data_type` adjusts in place.
        (DataType::Timestamp(from_unit, _), DataType::Timestamp(to_unit, _))
            if from_unit == to_unit =>
        {
            Ok(array.with_data_type(dt.clone()))
        }
        _ if &from == dt => Ok(array),
        _ => internal_err!("Cannot return {from} array as {dt}"),
    }
}

fn scalar_value(dt: &DataType, r: Option<i64>) -> Result<ScalarValue> {
    match dt {
        DataType::Date32 => Ok(ScalarValue::Date32(r.and_then(|v| v.to_i32()))),
        DataType::Timestamp(u, tz) => match u {
            TimeUnit::Second => Ok(ScalarValue::TimestampSecond(r, tz.clone())),
            TimeUnit::Millisecond => Ok(ScalarValue::TimestampMillisecond(r, tz.clone())),
            TimeUnit::Microsecond => Ok(ScalarValue::TimestampMicrosecond(r, tz.clone())),
            TimeUnit::Nanosecond => Ok(ScalarValue::TimestampNanosecond(r, tz.clone())),
        },
        t => Err(internal_error!("Unsupported data type: {t:?}")),
    }
}

/// Parse the optional timezone string carried by [`DataType::Timestamp`] into a
/// [`Tz`].
///
/// Returns `Ok(None)` when the timestamp type is timezone-naive.
pub(crate) fn parse_tz(tz: Option<&Rc<str>>) -> Result<Option<Tz>> {
    tz.map(|tz| tz.parse::<Tz>().map_err(|op| exec_error!("failed on timezone {tz}: {op:?}")))
        .transpose()
}
