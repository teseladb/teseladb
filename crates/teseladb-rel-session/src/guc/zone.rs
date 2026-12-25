//! Translated from `check_timezone` of commands/variable.c of the reference (see NOTICE): the name of a time zone.

use teseladb_names::rel::PRODUCT;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_types::datetime;

use super::table::Variable;
use super::{units, value};

const HOUR: f64 = 3600.0;
/// An offset has to be under a week, as in the POSIX rules.
const LIMIT: u64 = 24 * 7 * 3600;
/// The start of 2000 in seconds from 1970. Whoever is not at a whole minute then counts leap seconds.
const NEW_CENTURY: i64 = 946_684_800;

/// The name of a zone so many seconds east of UTC, as the POSIX rules write it: with the sign the other way round.
fn fixed(east: i64) -> Option<String> {
    if east.unsigned_abs() > LIMIT {
        return None;
    }
    let seconds = east.unsigned_abs();
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut offset = format!("{hours:02}");
    if minutes > 0 || rest > 0 {
        offset.push_str(&format!(":{minutes:02}"));
    }
    if rest > 0 {
        offset.push_str(&format!(":{rest:02}"));
    }
    let (sign, other) = if east < 0 { ('-', '+') } else { ('+', '-') };
    Some(format!("<{sign}{offset}>{other}{offset}"))
}

/// The seconds of `INTERVAL '…'`, which `SET TIME ZONE` leaves as a text.
fn interval(s: &mut Session, v: &Variable, given: &str) -> SqlResult<Option<i64>> {
    let rest = given[8..].trim_ascii_start();
    let Some(inside) = rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) else {
        return Err(value::wrong(v, given));
    };
    if inside.contains('\'') {
        return Err(value::wrong(v, given));
    }
    let args = [Some(Datum::text(inside)), Some(Oid::INVALID.into()), Some(Datum::Int4(-1))];
    let read = s.call(functions::F_INTERVAL_IN, Oid::INVALID, &args)?;
    let mut part = |field: &str| -> SqlResult<f64> {
        let args = [Some(Datum::text(field)), read.clone()];
        let part = s.call(functions::F_DATE_PART_TEXT_INTERVAL, Oid::INVALID, &args)?;
        part.map_or(Ok(0.0), |p| p.as_f64())
    };
    let refuse = |what: &str| {
        let detail = format!("Cannot specify {what} in time zone interval.");
        Err(value::wrong(v, given).detail(detail))
    };
    if part("year")? != 0.0 || part("month")? != 0.0 {
        return refuse("months");
    }
    if part("day")? != 0.0 {
        return refuse("days");
    }
    let seconds = part("hour")? * HOUR + part("minute")? * 60.0 + part("second")?;
    Ok(Some(seconds as i64))
}

/// The name of the zone a value means.
pub(super) fn check(s: &mut Session, v: &Variable, given: &str) -> SqlResult<String> {
    let is_interval = given.get(..8).is_some_and(|w| w.eq_ignore_ascii_case("interval"));
    let east = if is_interval {
        interval(s, v, given)?
    } else {
        units::parse_real(given, None).ok().map(|hours| (hours * HOUR) as i64)
    };
    if let Some(east) = east {
        let detail = "UTC timezone offset is out of range.";
        return fixed(east).ok_or_else(|| value::wrong(v, given).detail(detail));
    }
    // A colon is only for the names of the zones.
    let zone = datetime::named_zone(s, given).filter(|zone| !zone.name().starts_with(':'));
    let zone = zone.ok_or_else(|| value::wrong(v, given))?;
    if zone.at(NEW_CENTURY).is_some_and(|local| local.east % 60 != 0) {
        let message = format!("time zone \"{given}\" appears to use leap seconds");
        let detail = format!("{PRODUCT} does not support leap seconds.");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message).detail(detail));
    }
    Ok(zone.name().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names the reference shows for `SET timezone` with these numbers of hours.
    #[test]
    fn an_offset_has_the_name_the_reference_gives_it() {
        assert_eq!(fixed(12_600).as_deref(), Some("<+03:30>-03:30"));
        assert_eq!(fixed(-28_800).as_deref(), Some("<-08>+08"));
        assert_eq!(fixed(9_000).as_deref(), Some("<+02:30>-02:30"));
        assert_eq!(fixed(720_000), None);
        // A number of hours that does not fit.
        assert_eq!(fixed(i64::MIN), None);
    }
}
