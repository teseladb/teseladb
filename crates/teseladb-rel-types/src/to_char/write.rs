//! Dates, hours and intervals in the shape of a format.

use std::fmt::Write;
use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::format::{Action, Case, Field, Node, ordinal};
use crate::collation;
use crate::datetime::{self, DAYS, Interval, MONTHS, Parts, Tm};

/// The months in Roman numerals, from the last one.
pub const ROMAN_MONTHS: [&str; 12] =
    ["XII", "XI", "X", "IX", "VIII", "VII", "VI", "V", "IV", "III", "II", "I"];
/// The most bytes that a field of one letter takes.
const MAX_ITEM: usize = 12;

/// What a format can show.
pub struct Moment {
    year: i32,
    month: i32,
    day: i32,
    hour: i64,
    minute: i32,
    second: i32,
    micros: i32,
    weekday: i32,
    year_day: i32,
    east: i32,
    zone: Option<Rc<str>>,
    is_interval: bool,
}

impl Moment {
    /// A date and an hour.
    pub fn of_date(tm: &Tm) -> Moment {
        let day = tm.julian_day();
        Moment {
            year: tm.year,
            month: tm.month,
            day: tm.day,
            hour: tm.hour.into(),
            minute: tm.minute,
            second: tm.second,
            micros: tm.micros,
            weekday: datetime::weekday(day),
            year_day: day - datetime::julian_day(tm.year, 1, 1) + 1,
            east: tm.east,
            zone: tm.zone.clone(),
            is_interval: false,
        }
    }

    /// An interval.
    pub fn of_interval(span: Interval) -> Moment {
        let parts = Parts::of(span);
        Moment {
            year: parts.years,
            month: parts.months,
            day: span.days,
            hour: parts.hours,
            minute: parts.minutes,
            second: parts.seconds,
            micros: parts.micros,
            weekday: 0,
            year_day: span.months.wrapping_mul(30).wrapping_add(span.days),
            east: 0,
            zone: None,
            is_interval: true,
        }
    }

    /// The year without the zero, which is the one before the first.
    fn shown(&self, year: i32) -> i32 {
        if self.is_interval || year > 0 { year } else { -(year - 1) }
    }

    fn century(&self) -> i32 {
        match self.year {
            year if self.is_interval => year / 100,
            year if year > 0 => (year - 1) / 100 + 1,
            year => year / 100 - 1,
        }
    }

    /// The month in Roman numerals. An interval can have months before zero.
    fn roman_month(&self) -> Option<&'static str> {
        let at = match self.month {
            0 if self.year == 0 => return None,
            0 if self.year > 0 => 0,
            0 => 11,
            month if month < 0 => -(month + 1),
            month => 12 - month,
        };
        ROMAN_MONTHS.get(at as usize).copied()
    }
}

/// Whether a field has no meaning for an interval.
fn is_of_calendar(field: Field) -> bool {
    matches!(
        field,
        Field::Zone
            | Field::ZoneHour
            | Field::ZoneMinute
            | Field::Offset
            | Field::Era(_)
            | Field::MonthName
            | Field::MonthShort
            | Field::DayName
            | Field::DayShort
            | Field::Weekday
            | Field::IsoWeekday
    )
}

struct Writer<'s> {
    s: &'s mut Session,
    collation: Oid,
    out: String,
}

/// The text of a date, an hour or an interval in a format.
pub fn write(
    s: &mut Session,
    collation: Oid,
    nodes: &[Node],
    moment: &Moment,
) -> SqlResult<String> {
    let mut writer = Writer { s, collation, out: String::new() };
    for node in nodes {
        match node {
            Node::Action(action) => writer.field(action, moment)?,
            _ => writer.out.extend(node.character()),
        }
    }
    Ok(writer.out)
}

impl Writer<'_> {
    /// A number with zeros up to a width, which its sign does not take from, and the ending that the field asks for.
    fn number(&mut self, action: &Action, value: impl Into<i64>, width: usize) -> SqlResult<()> {
        self.number_as_wide(action, value, width, |v| v)
    }

    fn number_as_wide(
        &mut self,
        action: &Action,
        value: impl Into<i64>,
        width: usize,
        sign: impl FnOnce(i64) -> i64,
    ) -> SqlResult<()> {
        let value = value.into();
        let width = match width {
            _ if action.is_short => 0,
            0 => 0,
            _ => width + usize::from(sign(value) < 0),
        };
        self.put(action, &format!("{value:0width$}"))
    }

    fn put(&mut self, action: &Action, number: &str) -> SqlResult<()> {
        self.out.push_str(number);
        if let Some(case) = action.ordinal {
            self.out.push_str(ordinal(number, case)?);
        }
        Ok(())
    }

    /// A name with the letters of the field, with spaces up to a width.
    fn name(&mut self, action: &Action, name: &str, width: usize) -> SqlResult<()> {
        if action.is_local {
            // The names are the ones of the only language there is, but their letters are of the collation.
            let mut locale = |purpose| collation::needed(self.s, self.collation, purpose);
            let text = match action.case {
                Case::Upper => locale("upper() function")?.upper(name),
                Case::Lower => locale("lower() function")?.lower(name),
                Case::Title => locale("initcap() function")?.title(name),
            };
            self.out.push_str(&text);
            return Ok(());
        }
        let text = match action.case {
            Case::Upper => name.to_ascii_uppercase(),
            Case::Lower => name.to_ascii_lowercase(),
            Case::Title => name.to_owned(),
        };
        self.fill(action, &text, width);
        Ok(())
    }

    fn fill(&mut self, action: &Action, text: &str, width: usize) {
        let width = if action.is_short { 0 } else { width };
        // A `String` does not fail.
        let _ = write!(self.out, "{text:<width$}");
    }

    /// One of two marks, with dots or without them.
    fn mark(&mut self, action: &Action, letters: [char; 2], has_dots: bool) {
        for letter in letters {
            let letter =
                if action.case == Case::Lower { letter.to_ascii_lowercase() } else { letter };
            self.out.push(letter);
            if has_dots {
                self.out.push('.');
            }
        }
    }

    fn field(&mut self, action: &Action, m: &Moment) -> SqlResult<()> {
        if m.is_interval && is_of_calendar(action.field) {
            return Err(SqlError::new(
                states::INVALID_DATETIME_FORMAT,
                "invalid format specification for an interval value",
            )
            .hint("Intervals are not tied to specific calendar dates."));
        }
        match action.field {
            Field::Meridian(has_dots) => {
                let letter = if m.hour % 24 >= 12 { 'P' } else { 'A' };
                self.mark(action, [letter, 'M'], has_dots);
            }
            Field::Hour12 => {
                let hour = if m.hour % 12 == 0 { 12 } else { m.hour % 12 };
                return self.number_as_wide(action, hour, 2, |_| m.hour);
            }
            Field::Hour24 => return self.number(action, m.hour, 2),
            Field::Minute => return self.number(action, m.minute, 2),
            Field::Second => return self.number(action, m.second, 2),
            Field::Fraction(digits) => return self.fraction(action, m, digits),
            Field::Milliseconds => return self.fraction(action, m, 3),
            Field::Microseconds => return self.fraction(action, m, 6),
            Field::SecondOfDay => {
                let seconds = m.hour * 3600 + i64::from(m.minute * 60 + m.second);
                return self.number(action, seconds, 0);
            }
            Field::Zone | Field::ZoneHour | Field::ZoneMinute | Field::Offset => {
                return self.zone(action, m);
            }
            Field::MonthName | Field::MonthShort | Field::DayName | Field::DayShort => {
                return self.calendar_name(action, m);
            }
            Field::Era(has_dots) => {
                let letters = if m.year <= 0 { ['B', 'C'] } else { ['A', 'D'] };
                self.mark(action, letters, has_dots);
            }
            Field::Roman => {
                if let Some(month) = m.roman_month() {
                    let lower = month.to_ascii_lowercase();
                    self.fill(action, if action.case == Case::Lower { &lower } else { month }, 4);
                }
            }
            Field::Exact => {}
            _ => return self.date(action, m),
        }
        Ok(())
    }

    fn fraction(&mut self, action: &Action, m: &Moment, digits: u32) -> SqlResult<()> {
        let value = m.micros / 10i32.pow(6 - digits);
        self.put(action, &format!("{value:0width$}", width = digits as usize))
    }

    fn zone(&mut self, action: &Action, m: &Moment) -> SqlResult<()> {
        let (sign, east) = (if m.east >= 0 { '+' } else { '-' }, m.east.unsigned_abs());
        let (hours, minutes) = (east / 3600, east % 3600 / 60);
        let text = match action.field {
            Field::Zone => {
                let zone = m.zone.as_deref().unwrap_or_default();
                if zone.len() > action.name.len() * MAX_ITEM {
                    return Err(SqlError::new(
                        states::DATETIME_VALUE_OUT_OF_RANGE,
                        "time zone format value too long",
                    ));
                }
                if action.case == Case::Lower { zone.to_ascii_lowercase() } else { zone.to_owned() }
            }
            Field::ZoneHour => format!("{sign}{hours:02}"),
            Field::ZoneMinute => format!("{minutes:02}"),
            _ => {
                let width = if action.is_short { 0 } else { 2 };
                let hours = format!("{sign}{hours:0width$}");
                if east % 3600 == 0 { hours } else { format!("{hours}:{minutes:02}") }
            }
        };
        self.out.push_str(&text);
        Ok(())
    }

    fn calendar_name(&mut self, action: &Action, m: &Moment) -> SqlResult<()> {
        let is_day = matches!(action.field, Field::DayName | Field::DayShort);
        let name =
            if is_day { DAYS.get(m.weekday as usize) } else { MONTHS.get((m.month - 1) as usize) };
        let Some(name) = name else { return Ok(()) };
        if matches!(action.field, Field::DayShort | Field::MonthShort) {
            return self.name(action, &name[..3], 0);
        }
        self.name(action, name, 9)
    }

    fn date(&mut self, action: &Action, m: &Moment) -> SqlResult<()> {
        let iso = || datetime::iso_week(m.year, m.month, m.day);
        let julian = datetime::julian_day(m.year, m.month, m.day);
        match action.field {
            Field::Month => self.number(action, m.month, 2),
            Field::YearDay => self.as_wide(action, m.year_day, 3),
            Field::IsoYearDay => {
                let first = datetime::week_day(iso().0, 1);
                self.as_wide(action, julian.wrapping_sub(first).wrapping_add(1), 3)
            }
            Field::Day => self.as_wide(action, m.day, 2),
            Field::Weekday => self.number(action, m.weekday + 1, 0),
            Field::IsoWeekday => self.number(action, if m.weekday == 0 { 7 } else { m.weekday }, 0),
            Field::Week => self.as_wide(action, m.year_day.wrapping_sub(1) / 7 + 1, 2),
            Field::IsoWeek => self.as_wide(action, iso().1, 2),
            Field::MonthWeek => self.number(action, m.day.wrapping_sub(1) / 7 + 1, 0),
            Field::Quarter if m.month == 0 => Ok(()),
            Field::Quarter => self.number(action, (m.month - 1) / 3 + 1, 0),
            Field::Century => self.number(action, m.century(), 2),
            Field::Julian => self.number(action, julian, 0),
            Field::YearWithComma => {
                let year = m.shown(m.year);
                let thousands = year / 1000;
                self.put(action, &format!("{thousands},{:03}", year - thousands * 1000))
            }
            Field::Year(digits) => self.year(action, m, m.year, digits),
            Field::IsoYear(digits) => self.year(action, m, iso().0, digits),
            _ => Ok(()),
        }
    }

    /// A number whose sign takes from its width.
    fn as_wide(&mut self, action: &Action, value: i32, width: usize) -> SqlResult<()> {
        self.number_as_wide(action, value, width, |_| 0)
    }

    /// The last digits of a year. Its width is the one of the year of the calendar.
    fn year(&mut self, action: &Action, m: &Moment, year: i32, digits: usize) -> SqlResult<()> {
        let year = m.shown(year);
        let year = if digits == 4 { year } else { year % 10i32.pow(digits as u32) };
        let width = if digits == 1 { 0 } else { digits };
        self.number_as_wide(action, year, width, |_| m.shown(m.year).into())
    }
}
