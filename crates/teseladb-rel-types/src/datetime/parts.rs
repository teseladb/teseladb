//! The parts of dates and times that `extract`, `date_part` and `date_trunc` give.

use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

use super::tokens::{Token, Unit, interval_token, unit_token};
use super::{DAY, Special, Tm, days_in_month, iso_week, julian_day, week_day, weekday};
use crate::numeric::{self, Numeric};
use crate::support::clip;

/// The longest name of a unit.
const MAX_NAME: usize = 63;

/// The names of the types in the errors of a unit.
pub mod type_name {
    pub const DATE: &str = "date";
    pub const TIME: &str = "time without time zone";
    pub const TIME_ZONED: &str = "time with time zone";
    pub const TIMESTAMP: &str = "timestamp without time zone";
    pub const TIMESTAMP_ZONED: &str = "timestamp with time zone";
    pub const INTERVAL: &str = "interval";
}

/// The name of a unit as an identifier.
pub fn unit_name(name: &str) -> String {
    clip(&name.to_ascii_lowercase(), MAX_NAME).to_owned()
}

/// The part that a call asks for.
pub struct Asked {
    name: String,
    type_name: &'static str,
    /// Whether it wants a `numeric` and not a `double precision`.
    is_exact: bool,
}

/// What the name of a part is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// A part.
    Unit(Unit),
    /// A word that is a date, of which only `epoch` is a part.
    Word(Special),
}

impl Asked {
    /// The part with a name, for `extract` and `date_part`.
    pub fn new(name: &str, type_name: &'static str, is_exact: bool) -> SqlResult<(Asked, Part)> {
        let asked = Asked { name: unit_name(name), type_name, is_exact };
        match unit_token(&asked.name) {
            Some(Token::Unit(unit)) => Ok((asked, Part::Unit(unit))),
            Some(Token::Reserved(word)) => Ok((asked, Part::Word(word))),
            _ => Err(asked.unknown()),
        }
    }

    /// The unit with a name, for `date_trunc`.
    pub fn to_truncate(name: &str, type_name: &'static str) -> SqlResult<(Asked, Unit)> {
        let asked = Asked { name: unit_name(name), type_name, is_exact: true };
        match interval_token(&asked.name) {
            Some(Token::Unit(unit)) => Ok((asked, unit)),
            _ => Err(asked.unknown()),
        }
    }

    /// The error of a name that is not of a part.
    #[cold]
    pub fn unknown(&self) -> SqlError {
        let message = format!("unit \"{}\" not recognized for type {}", self.name, self.type_name);
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    }

    /// The error of a part that the type does not have.
    #[cold]
    pub fn unsupported(&self) -> SqlError {
        let message = format!("unit \"{}\" not supported for type {}", self.name, self.type_name);
        SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
    }

    /// A whole number.
    pub fn whole(&self, value: i64) -> Datum {
        if self.is_exact { Numeric::from(value).into() } else { (value as f64).into() }
    }

    /// A number with decimals, exact or near.
    pub fn decimal(&self, value: i128, scale: i32, near: f64) -> Datum {
        if self.is_exact { numeric::scaled(value, scale).into() } else { near.into() }
    }

    /// One of the infinities.
    pub fn infinite(&self, is_negative: bool) -> SqlResult<Datum> {
        if self.is_exact {
            let name = if is_negative { "-Infinity" } else { "Infinity" };
            return Ok(numeric::parse(name, -1)?.into());
        }
        Ok(if is_negative { f64::NEG_INFINITY } else { f64::INFINITY }.into())
    }

    /// The parts of the hour that all types with one have.
    pub fn of_time(&self, unit: Unit, tm: &Tm) -> Option<Datum> {
        let (second, micros) = (i64::from(tm.second), i64::from(tm.micros));
        let all = second * 1_000_000 + micros;
        let (second, micros) = (second as f64, micros as f64);
        Some(match unit {
            Unit::Microsecond => self.whole(all),
            Unit::Millisecond => self.decimal(all.into(), 3, second * 1000.0 + micros / 1000.0),
            Unit::Second => self.decimal(all.into(), 6, second + micros / 1_000_000.0),
            Unit::Minute => self.whole(tm.minute.into()),
            Unit::Hour => self.whole(tm.hour.into()),
            _ => return None,
        })
    }

    /// The parts of a zone some seconds west of UTC.
    pub fn of_zone(&self, unit: Unit, west: i32) -> Option<Datum> {
        let value = match unit {
            Unit::Zone => -west,
            Unit::ZoneMinute => -west / 60 % 60,
            Unit::ZoneHour => -west / 3600,
            _ => return None,
        };
        Some(self.whole(value.into()))
    }

    /// The day counted from 4714 BC, with its fraction.
    pub fn julian(&self, tm: &Tm) -> SqlResult<Datum> {
        let day = tm.julian_day();
        if !self.is_exact {
            let seconds = (tm.hour * 60 + tm.minute) * 60 + tm.second;
            let seconds = f64::from(seconds) + f64::from(tm.micros) / 1_000_000.0;
            return Ok((f64::from(day) + seconds / 86_400.0).into());
        }
        let fraction = numeric::div(&tm.time().into(), &DAY.into())?;
        Ok(numeric::add(&i64::from(day).into(), &fraction)?.into())
    }
}

/// Divides a year that can be before the first one, whose number is 0.
fn period(year: i32, years: i32) -> i32 {
    if year > 0 { (year + years - 1) / years } else { -((years - year) / years) }
}

/// The parts that a date has.
pub fn of_date(unit: Unit, tm: &Tm) -> Option<i64> {
    let (year, month, day) = (tm.year, tm.month, tm.day);
    // The year before the first one is the first before Christ.
    let shown = |year: i32| if year > 0 { year } else { year - 1 };
    let value = match unit {
        Unit::Day => day,
        Unit::Month => month,
        Unit::Quarter => (month - 1) / 3 + 1,
        Unit::Week => iso_week(year, month, day).1,
        Unit::Year => shown(year),
        Unit::Decade if year >= 0 => year / 10,
        Unit::Decade => -((9 - year) / 10),
        Unit::Century => period(year, 100),
        Unit::Millennium => period(year, 1000),
        Unit::IsoYear => shown(iso_week(year, month, day).0),
        Unit::Weekday => weekday(tm.julian_day()),
        Unit::IsoWeekday => match weekday(tm.julian_day()) {
            0 => 7,
            day => day,
        },
        Unit::YearDay => tm.julian_day() - julian_day(year, 1, 1) + 1,
        _ => return None,
    };
    Some(value.into())
}

/// Whether a date can be cut at a unit.
pub fn can_truncate(unit: Unit) -> bool {
    !matches!(
        unit,
        Unit::Julian
            | Unit::Weekday
            | Unit::YearDay
            | Unit::Zone
            | Unit::ZoneHour
            | Unit::ZoneMinute
            | Unit::IsoYear
            | Unit::IsoWeekday
    )
}

/// Cuts a date and an hour at a unit. It says whether the date or the hour of the day changed.
pub fn truncate(unit: Unit, tm: &mut Tm) -> bool {
    match unit {
        Unit::Microsecond => return false,
        Unit::Millisecond => {
            tm.micros = tm.micros / 1000 * 1000;
            return false;
        }
        Unit::Week => {
            let (year, week) = iso_week(tm.year, tm.month, tm.day);
            tm.set_date(week_day(year, week));
        }
        _ => {}
    }
    tm.micros = 0;
    if unit == Unit::Second {
        return false;
    }
    tm.second = 0;
    if unit == Unit::Minute {
        return false;
    }
    tm.minute = 0;
    if unit == Unit::Hour {
        return false;
    }
    tm.hour = 0;
    if matches!(unit, Unit::Day | Unit::Week) {
        return true;
    }
    tm.day = 1;
    if unit == Unit::Month {
        return true;
    }
    tm.month = (tm.month - 1) / 3 * 3 + 1;
    if unit == Unit::Quarter {
        return true;
    }
    tm.month = 1;
    tm.year = match unit {
        Unit::Decade if tm.year > 0 => tm.year / 10 * 10,
        Unit::Decade => -((9 - tm.year) / 10) * 10,
        Unit::Century => first_year(tm.year, 100),
        Unit::Millennium => first_year(tm.year, 1000),
        _ => tm.year,
    };
    true
}

/// The first year of a century or of a millennium.
fn first_year(year: i32, years: i32) -> i32 {
    let period = period(year, years) * years;
    if year > 0 { period - years + 1 } else { period + 1 }
}

/// Adds months to a date, whose day is then no later than the last one of its month.
pub fn add_months(tm: &mut Tm, months: i32) -> Option<()> {
    let month = tm.month.checked_add(months)?;
    tm.year += (month - 1).div_euclid(12);
    tm.month = (month - 1).rem_euclid(12) + 1;
    tm.day = tm.day.min(days_in_month(tm.year, tm.month));
    Some(())
}
