// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_sqlplan::expr::ScalarUDF;

/// The functions and helpers of `common`.
pub mod common;
/// The functions and helpers of `current_date`.
pub mod current_date;
/// The functions and helpers of `current_time`.
pub mod current_time;
/// The functions and helpers of `date_bin`.
pub mod date_bin;
/// The functions and helpers of `date_part`.
pub mod date_part;
/// The functions and helpers of `date_trunc`.
pub mod date_trunc;
/// The functions and helpers of `from_unixtime`.
pub mod from_unixtime;
/// The functions and helpers of `make_date`.
pub mod make_date;
/// The functions and helpers of `make_time`.
pub mod make_time;
/// The functions and helpers of `now`.
pub mod now;
pub mod planner;
/// The functions and helpers of `timezone`.
pub mod timezone;
/// The functions and helpers of `to_char`.
pub mod to_char;
/// The functions and helpers of `to_date`.
pub mod to_date;
/// The functions and helpers of `to_local_time`.
pub mod to_local_time;
/// The functions and helpers of `to_time`.
pub mod to_time;
/// The functions and helpers of `to_timestamp`.
pub mod to_timestamp;
/// The functions and helpers of `to_unixtime`.
pub mod to_unixtime;

// create UDFs
make_udf_function!(current_date::CurrentDateFunc, current_date);
make_udf_function!(current_time::CurrentTimeFunc, current_time);
make_udf_function!(date_bin::DateBinFunc, date_bin);
make_udf_function!(date_part::DatePartFunc, date_part);
make_udf_function!(date_trunc::DateTruncFunc, date_trunc);
make_udf_function!(make_date::MakeDateFunc, make_date);
make_udf_function!(make_time::MakeTimeFunc, make_time);
make_udf_function!(timezone::TimezoneFunc, timezone);
make_udf_function!(to_char::ToCharFunc, to_char);
make_udf_function!(to_date::ToDateFunc, to_date);
make_udf_function!(to_local_time::ToLocalTimeFunc, to_local_time);
make_udf_function!(to_time::ToTimeFunc, to_time);
make_udf_function!(to_unixtime::ToUnixtimeFunc, to_unixtime);
make_udf_function_with_config!(from_unixtime::FromUnixtimeFunc, from_unixtime);
make_udf_function_with_config!(to_timestamp::ToTimestampFunc, to_timestamp);
make_udf_function_with_config!(to_timestamp::ToTimestampSecondsFunc, to_timestamp_seconds);
make_udf_function_with_config!(to_timestamp::ToTimestampMillisFunc, to_timestamp_millis);
make_udf_function_with_config!(to_timestamp::ToTimestampMicrosFunc, to_timestamp_micros);
make_udf_function_with_config!(to_timestamp::ToTimestampNanosFunc, to_timestamp_nanos);

// create UDF with config
make_udf_function_with_config!(now::NowFunc, now);

// we cannot currently use the export_functions macro since it doesn't handle
// functions with varargs currently

/// The functions and helpers of `expr_fn`.
pub mod expr_fn {
    use teseladb_sqlplan::expr::Expr;

    export_functions!((
        current_date,
        "returns current UTC date as a Date32 value",
    ),(
        current_time,
        "returns current UTC time as a Time64 value",
    ),(
        from_unixtime,
        "converts an integer of epoch seconds to a second-precision timestamp",
        @config unixtime
    ),(
        date_bin,
        "coerces an arbitrary timestamp to the start of the nearest specified interval",
        stride source origin
    ),(
        date_part,
        "extracts a subfield from the date",
        part date
    ),(
        date_trunc,
        "truncates the date to a specified level of precision",
        part date
    ),(
        make_date,
        "make a date from year, month and day component parts",
        year month day
    ),(
        make_time,
        "make a time from hour, minute and second component parts",
        hour minute second
    ),(
        now,
        "returns the current timestamp in nanoseconds, using the same value for all instances of now() in same statement",
        @config
    ),
    (
        to_local_time,
        "converts a timezone-aware timestamp to local time (with no offset or timezone information), i.e. strips off the timezone from the timestamp",
        args,
    ),
    (
        to_unixtime,
        "converts a value to seconds since the unix epoch",
        args,
    ),(
        to_time,
        "converts a string and optional formats to a `Time64(Nanoseconds)`",
        args,
    ),(
        to_timestamp,
        "converts a string and optional formats to a `Timestamp(Nanoseconds, TimeZone)`",
        @config args,
    ),(
        to_timestamp_seconds,
        "converts a string and optional formats to a `Timestamp(Seconds, TimeZone)`",
        @config args,
    ),(
        to_timestamp_millis,
        "converts a string and optional formats to a `Timestamp(Milliseconds, TimeZone)`",
        @config args,
    ),(
        to_timestamp_micros,
        "converts a string and optional formats to a `Timestamp(Microseconds, TimeZone)`",
        @config args,
    ),(
        to_timestamp_nanos,
        "converts a string and optional formats to a `Timestamp(Nanoseconds, TimeZone)`",
        @config args,
    ));

    /// Returns a string representation of a date, time, timestamp or duration based
    /// on a Chrono pattern.
    ///
    /// The syntax for the patterns can be found at
    /// <https://docs.rs/chrono/latest/chrono/format/strftime/index.html>
    ///
    pub fn to_char(datetime: Expr, format: Expr) -> Expr {
        super::to_char().call(vec![datetime, format])
    }

    /// To date.
    pub fn to_date(args: Vec<Expr>) -> Expr {
        super::to_date().call(args)
    }
}

/// Functions.
pub fn functions() -> Vec<Rc<ScalarUDF>> {
    use teseladb_sqlplan::common::config::ConfigOptions;
    let config = ConfigOptions::default();
    vec![
        current_date(),
        current_time(),
        date_bin(),
        date_part(),
        date_trunc(),
        from_unixtime(&config),
        make_date(),
        make_time(),
        now(&config),
        timezone(),
        to_char(),
        to_date(),
        to_local_time(),
        to_time(),
        to_unixtime(),
        to_timestamp(&config),
        to_timestamp_seconds(&config),
        to_timestamp_millis(&config),
        to_timestamp_micros(&config),
        to_timestamp_nanos(&config),
    ]
}
