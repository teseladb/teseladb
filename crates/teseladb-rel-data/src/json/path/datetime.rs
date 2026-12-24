//! The dates and the instants of a path.

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, Oid, Session, Severity, SqlError, SqlResult, functions as f,
    states,
};

use super::exec::error;
use super::flat::Node;
use super::kind::Kind;
use super::value::{Moment, Value};
use crate::json::category::datetime_text;
use crate::support::{Fail, Read};

/// The formats of ISO 8601 that are tried in turn: a date, a time with a zone and without it, and an instant with a zone
/// and without it.
const FORMATS: [&str; 13] = [
    "yyyy-mm-dd",
    "HH24:MI:SS.USTZ",
    "HH24:MI:SSTZ",
    "HH24:MI:SS.US",
    "HH24:MI:SS",
    "yyyy-mm-dd HH24:MI:SS.USTZ",
    "yyyy-mm-dd HH24:MI:SSTZ",
    "yyyy-mm-dd\"T\"HH24:MI:SS.USTZ",
    "yyyy-mm-dd\"T\"HH24:MI:SSTZ",
    "yyyy-mm-dd HH24:MI:SS.US",
    "yyyy-mm-dd HH24:MI:SS",
    "yyyy-mm-dd\"T\"HH24:MI:SS.US",
    "yyyy-mm-dd\"T\"HH24:MI:SS",
];

const MICROSECONDS: i64 = 1_000_000;
/// The largest precision of a time.
const MAX_PRECISION: i32 = 6;

/// Calls a function of the crate of the scalar types that has no row in `pg_proc`.
fn call_unlisted(
    s: &mut Session,
    name: &str,
    args: &[Option<Datum>],
    result_type: Oid,
) -> Read<(Option<Datum>, FnState)> {
    let function = s.functions().get(name).ok_or_else(|| {
        SqlError::unsupported(format!("the function {name} is not in this server"))
    })?;
    let some = s.function(f::F_JSONPATH_IN)?;
    let types = args.iter().map(|a| if a.is_some() { t::TEXTOID } else { Oid::INVALID });
    let info = FnInfo {
        name: name.into(),
        source: name.into(),
        arg_types: types.collect(),
        result_type,
        function: Some(function),
        ..(*some).clone()
    };
    let mut state = FnState { soft_error: Some(None), ..FnState::default() };
    let mut call =
        FnCall { args, collation: DEFAULT_COLLATION_OID, info: &info, state: &mut state };
    let value = s.invoke(&mut call)?;
    match state.soft_error.take().flatten() {
        Some(e) => Err(Fail::Soft(e)),
        None => Ok((value, state)),
    }
}

/// What `parse_datetime` leaves about the value it gives: its type, its modifier and the seconds west of its zone.
pub type ParsedMoment = (Oid, i32, i32);

/// Reads a date or an instant with a format. The type is that of what the format has.
fn read(s: &mut Session, text: &Datum, format: &Datum) -> Read<Moment> {
    let args = [Some(text.clone()), Some(format.clone()), Some(true.into())];
    let (value, state) = call_unlisted(s, "parse_datetime", &args, Oid::INVALID)?;
    let about = state.extra.and_then(|e| e.downcast::<ParsedMoment>().ok());
    let (Some(value), Some(about)) = (value, about) else {
        return Err(SqlError::internal("parse_datetime gave nothing").into());
    };
    Ok(Moment { value, type_oid: about.0, offset: about.2 })
}

/// Whether a format has a time zone.
pub(super) fn format_has_zone(s: &mut Session, format: &[u8]) -> SqlResult<bool> {
    let args = [Some(Datum::bytes(format))];
    let (value, _) = call_unlisted(s, "datetime_format_has_tz", &args, t::BOOLOID)?;
    value.map_or(Ok(false), |v| v.as_bool())
}

fn check_zoned(zoned: bool, from: &str, to: &str) -> SqlResult<()> {
    if zoned {
        return Ok(());
    }
    Err(SqlError::new(
        states::FEATURE_NOT_SUPPORTED,
        format!("cannot convert value from {from} to {to} without time zone usage"),
    )
    .hint("Use *_tz() function for time zone support."))
}

fn wrong(message: String) -> SqlError {
    error(states::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION, message)
}

fn need(s: &mut Session, function: Oid, args: &[Option<Datum>]) -> SqlResult<Datum> {
    s.call(function, DEFAULT_COLLATION_OID, args)?
        .ok_or_else(|| SqlError::internal("a function of dates gave a null"))
}

/// `.datetime()`, `.date()`, `.time()`, `.time_tz()`, `.timestamp()` and `.timestamp_tz()`.
pub(super) fn method(
    s: &mut Session,
    node: &Node<'_>,
    value: &Value,
    zoned: bool,
) -> SqlResult<Result<Value, SqlError>> {
    let (kind, name) = (node.kind, node.kind.name());
    let Value::String(text) = value else {
        return Ok(Err(wrong(format!(
            "jsonpath item method .{name}() can only be applied to a string"
        ))));
    };
    let text = Datum::bytes(text);
    let argument = if kind == Kind::Date { None } else { node.left()? };
    if let (Kind::Datetime, Some(format)) = (kind, &argument) {
        return match read(s, &text, &Datum::bytes(format.text()?)) {
            Ok(moment) => Ok(Ok(Value::Moment(moment))),
            Err(Fail::Soft(e)) => Ok(Err(e)),
            Err(Fail::Hard(e)) => Err(e),
        };
    }
    let precision = match argument.map(|a| a.number()).transpose()? {
        None => None,
        Some(number) => match number.to_integer::<i32>("integer") {
            Ok(n) => Some(n),
            Err(_) => {
                return Ok(Err(wrong(format!(
                    "time precision of jsonpath item method .{name}() is out of range for type integer"
                ))));
            }
        },
    };
    let mut read_as = None;
    for format in FORMATS {
        match read(s, &text, &format.into()) {
            Ok(moment) => {
                read_as = Some(moment);
                break;
            }
            Err(Fail::Soft(_)) => {}
            Err(Fail::Hard(e)) => return Err(e),
        }
    }
    let not_recognized = || {
        let text = String::from_utf8_lossy(text.as_bytes().unwrap_or_default()).into_owned();
        wrong(format!("{name} format is not recognized: \"{text}\""))
    };
    let Some(moment) = read_as else {
        let e = not_recognized();
        return Ok(Err(if kind == Kind::Datetime {
            e.hint("Use a datetime template argument to specify the input data format.")
        } else {
            e
        }));
    };
    if kind == Kind::Datetime {
        return Ok(Ok(Value::Moment(moment)));
    }
    let Some(moment) = convert(s, kind, moment, zoned)? else { return Ok(Err(not_recognized())) };
    let Some(precision) = precision else { return Ok(Ok(Value::Moment(moment))) };
    let precision = check_precision(s, kind, precision)?;
    let function = match kind {
        Kind::Time => f::F_TIME_TIME_INT4,
        Kind::TimeTz => f::F_TIMETZ_TIMETZ_INT4,
        Kind::Timestamp => f::F_TIMESTAMP_TIMESTAMP_INT4,
        _ => f::F_TIMESTAMPTZ_TIMESTAMPTZ_INT4,
    };
    let value = need(s, function, &[Some(moment.value), Some(precision.into())])?;
    Ok(Ok(Value::Moment(Moment { value, ..moment })))
}

/// The precision of a type of times, with a warning if it is more than there is.
fn check_precision(s: &mut Session, kind: Kind, precision: i32) -> SqlResult<i32> {
    let name = if matches!(kind, Kind::Time | Kind::TimeTz) { "TIME" } else { "TIMESTAMP" };
    let zone =
        if matches!(kind, Kind::TimeTz | Kind::TimestampTz) { " WITH TIME ZONE" } else { "" };
    if precision < 0 {
        return Err(error(
            states::INVALID_PARAMETER_VALUE,
            format!("{name}({precision}){zone} precision must not be negative"),
        ));
    }
    if precision > MAX_PRECISION {
        s.notice(SqlError::message(
            Severity::Warning,
            states::INVALID_PARAMETER_VALUE,
            format!(
                "{name}({precision}){zone} precision reduced to maximum allowed, {MAX_PRECISION}"
            ),
        ));
    }
    Ok(precision.min(MAX_PRECISION))
}

/// Makes a value of the type of a method. `None` says that the type of the value has nothing for it.
fn convert(s: &mut Session, kind: Kind, moment: Moment, zoned: bool) -> SqlResult<Option<Moment>> {
    let to = match kind {
        Kind::Date => t::DATEOID,
        Kind::Time => t::TIMEOID,
        Kind::TimeTz => t::TIMETZOID,
        Kind::Timestamp => t::TIMESTAMPOID,
        _ => t::TIMESTAMPTZOID,
    };
    if moment.type_oid == to {
        return Ok(Some(moment));
    }
    // The function, and the names of both types when it uses the zone of the session.
    let (function, uses_zone) = match (moment.type_oid, to) {
        (t::TIMESTAMPOID, t::DATEOID) => (f::F_DATE_TIMESTAMP, None),
        (t::TIMESTAMPTZOID, t::DATEOID) => (f::F_DATE_TIMESTAMPTZ, Some(("timestamptz", "date"))),
        (t::TIMETZOID, t::TIMEOID) => (f::F_TIME_TIMETZ, Some(("timetz", "time"))),
        (t::TIMESTAMPOID, t::TIMEOID) => (f::F_TIME_TIMESTAMP, None),
        (t::TIMESTAMPTZOID, t::TIMEOID) => (f::F_TIME_TIMESTAMPTZ, Some(("timestamptz", "time"))),
        (t::TIMEOID, t::TIMETZOID) => (f::F_TIMETZ_TIME, Some(("time", "timetz"))),
        (t::TIMESTAMPTZOID, t::TIMETZOID) => (f::F_TIMETZ_TIMESTAMPTZ, None),
        (t::DATEOID, t::TIMESTAMPOID) => (f::F_TIMESTAMP_DATE, None),
        (t::TIMESTAMPTZOID, t::TIMESTAMPOID) => {
            (f::F_TIMESTAMP_TIMESTAMPTZ, Some(("timestamptz", "timestamp")))
        }
        (t::DATEOID, t::TIMESTAMPTZOID) => (f::F_TIMESTAMPTZ_DATE, Some(("date", "timestamptz"))),
        (t::TIMESTAMPOID, t::TIMESTAMPTZOID) => {
            (f::F_TIMESTAMPTZ_TIMESTAMP, Some(("timestamp", "timestamptz")))
        }
        _ => return Ok(None),
    };
    if let Some((from, to)) = uses_zone {
        check_zoned(zoned, from, to)?;
    }
    let value = need(s, function, &[Some(moment.value.clone())])?;
    let mut offset = moment.offset;
    if to == t::TIMESTAMPTZOID {
        // The zone of the session at that moment: what goes from the local time to the instant.
        let local = match moment.type_oid {
            t::DATEOID => need(s, f::F_TIMESTAMP_DATE, &[Some(moment.value)])?,
            _ => moment.value,
        };
        let seconds = value.as_i64()?.wrapping_sub(local.as_i64()?) / MICROSECONDS;
        offset = i32::try_from(seconds).unwrap_or(offset);
    }
    Ok(Some(Moment { value, type_oid: to, offset }))
}

/// The text of a date or of an instant, in the format of XML Schema and in its own zone.
pub(super) fn to_text(s: &mut Session, moment: &Moment) -> SqlResult<Vec<u8>> {
    let instant = moment.value.as_i64();
    if moment.type_oid != t::TIMESTAMPTZOID {
        return datetime_text(s, &moment.value, moment.type_oid);
    }
    let instant = instant?;
    if matches!(instant, i64::MIN | i64::MAX) {
        return datetime_text(s, &moment.value, t::TIMESTAMPOID);
    }
    let local = instant - i64::from(moment.offset) * MICROSECONDS;
    let mut text = datetime_text(s, &local.into(), t::TIMESTAMPOID)?;
    let seconds = moment.offset.unsigned_abs();
    let sign = if moment.offset <= 0 { '+' } else { '-' };
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut zone = format!("{sign}{hours:02}:{minutes:02}");
    if seconds != 0 {
        zone.push_str(&format!(":{seconds:02}"));
    }
    // The era goes after the zone.
    let end = if text.ends_with(b" BC") { text.len() - 3 } else { text.len() };
    text.splice(end..end, zone.into_bytes());
    Ok(text)
}

/// Compares two dates or instants. `None` says that their types are not comparable.
pub(super) fn compare(
    s: &mut Session,
    a: &Moment,
    b: &Moment,
    zoned: bool,
) -> SqlResult<Option<Ordering>> {
    let (mut x, mut y) = (a.value.clone(), b.value.clone());
    let to_zone = |s: &mut Session, time: Datum| {
        check_zoned(zoned, "time", "timetz")?;
        need(s, f::F_TIMETZ_TIME, &[Some(time)])
    };
    let (function, uses_zone) = match (a.type_oid, b.type_oid) {
        (t::DATEOID, t::DATEOID) => (f::F_DATE_CMP, None),
        (t::DATEOID, t::TIMESTAMPOID) => (f::F_DATE_CMP_TIMESTAMP, None),
        (t::DATEOID, t::TIMESTAMPTZOID) => (f::F_DATE_CMP_TIMESTAMPTZ, Some("date")),
        (t::TIMEOID, t::TIMEOID) => (f::F_TIME_CMP, None),
        (t::TIMEOID, t::TIMETZOID) => {
            x = to_zone(s, x)?;
            (f::F_TIMETZ_CMP, None)
        }
        (t::TIMETZOID, t::TIMEOID) => {
            y = to_zone(s, y)?;
            (f::F_TIMETZ_CMP, None)
        }
        (t::TIMETZOID, t::TIMETZOID) => (f::F_TIMETZ_CMP, None),
        (t::TIMESTAMPOID, t::DATEOID) => (f::F_TIMESTAMP_CMP_DATE, None),
        (t::TIMESTAMPOID, t::TIMESTAMPOID) => (f::F_TIMESTAMP_CMP, None),
        (t::TIMESTAMPOID, t::TIMESTAMPTZOID) => (f::F_TIMESTAMP_CMP_TIMESTAMPTZ, Some("timestamp")),
        (t::TIMESTAMPTZOID, t::DATEOID) => (f::F_TIMESTAMPTZ_CMP_DATE, Some("date")),
        (t::TIMESTAMPTZOID, t::TIMESTAMPOID) => (f::F_TIMESTAMPTZ_CMP_TIMESTAMP, Some("timestamp")),
        (t::TIMESTAMPTZOID, t::TIMESTAMPTZOID) => (f::F_TIMESTAMPTZ_CMP, None),
        _ => return Ok(None),
    };
    if let Some(from) = uses_zone {
        check_zoned(zoned, from, "timestamptz")?;
    }
    let order = need(s, function, &[Some(x), Some(y)])?.as_i32()?;
    Ok(Some(order.cmp(&0)))
}
