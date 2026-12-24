//! Dates and hours read with a format.

use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::format::{Action, Calendar, Contents, Field, Node, is_separator};
use super::write::ROMAN_MONTHS;
use crate::collation;
use crate::datetime::{
    self, DAYS, Fault, MONTHS, Tm, Tz, ZoneName, abbreviation_offset, days_in_month,
    decode_abbreviation_prefix, field, validate_date, week_day,
};
use crate::numutils::is_space;

/// The hours that a zone can be from UTC.
const MAX_ZONE_HOURS: i32 = 15;
const ERAS: [&str; 2] = ["ad", "bc"];
const LONG_ERAS: [&str; 2] = ["a.d.", "b.c."];
const MERIDIANS: [&str; 2] = ["am", "pm"];
const LONG_MERIDIANS: [&str; 2] = ["a.m.", "p.m."];

/// The zone of the text.
#[derive(Clone, Debug)]
enum Zone {
    /// Seconds east of UTC.
    Fixed(i32),
    /// An abbreviation and its zone, which says its distance on the date.
    Dynamic(String, Rc<Tz>),
}

/// The values of the fields, which are 0 without them.
#[derive(Debug, Default)]
struct Values {
    calendar: Calendar,
    hour: i32,
    pm: i32,
    minute: i32,
    second: i32,
    second_of_day: i32,
    weekday: i32,
    day: i32,
    year_day: i32,
    month: i32,
    millis: i32,
    year: i32,
    bc: i32,
    week: i32,
    month_week: i32,
    century: i32,
    julian: i32,
    micros: i32,
    year_digits: usize,
    is_12_hour: bool,
    zone_sign: i32,
    zone_hour: i32,
    zone_minute: i32,
    precision: i32,
    zone: Option<Zone>,
}

/// What a text has.
pub struct Moment {
    /// The date and the hour.
    pub tm: Tm,
    /// The seconds west of UTC, if the text says its zone.
    pub west: Option<i32>,
    /// The decimals of the seconds that the format says, or 0.
    pub precision: i32,
    /// What the format has.
    pub contents: Contents,
}

struct Reader<'a> {
    s: &'a mut Session,
    collation: Oid,
    text: &'a str,
    at: usize,
    values: Values,
    is_standard: bool,
    is_exact: bool,
    /// The spaces skipped after the last field.
    skipped: i32,
}

fn bad(message: String) -> SqlError {
    SqlError::new(states::INVALID_DATETIME_FORMAT, message)
}

/// Puts the value of a field, which cannot have two.
fn set(place: &mut i32, value: i32, action: &Action) -> SqlResult<()> {
    if *place != 0 && *place != value {
        let name = action.name;
        return Err(bad(format!("conflicting values for \"{name}\" field in formatting string"))
            .detail("This value contradicts a previous setting for the same field type."));
    }
    *place = value;
    Ok(())
}

/// Whether what follows a field cannot be a digit, so that the field takes all the digits there are.
fn ends_number(nodes: &[Node]) -> bool {
    match nodes {
        [Node::Action(Action { ordinal: Some(_), .. }), ..] | [_] => true,
        [_, Node::Action(next), ..] => !next.is_digit,
        [_, next, ..] => !next.character().is_some_and(|c| c.is_ascii_digit()),
        [] => false,
    }
}

/// The century of a year without it, near 2020.
fn near_2020(year: i32) -> i32 {
    match year {
        ..70 => year + 2000,
        70..100 => year + 1900,
        100..520 => year + 2000,
        520..1000 => year + 1000,
        _ => year,
    }
}

/// A number as `scanf` reads it, and what follows it.
fn scan(text: &str, width: usize) -> Option<(i32, &str)> {
    let text = text.trim_start_matches(|c| u8::try_from(c).is_ok_and(is_space));
    let sign = usize::from(text.starts_with(['-', '+']));
    let digits = text.bytes().skip(sign).take_while(u8::is_ascii_digit).count();
    let digits = digits.min(width.saturating_sub(sign));
    let (number, rest) = text.split_at(sign + digits);
    let limit = if number.starts_with('-') { i64::MIN } else { i64::MAX };
    (digits > 0).then(|| (number.parse().unwrap_or(limit) as i32, rest))
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn next(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_char(&mut self) {
        self.at += self.rest().chars().next().map_or(0, char::len_utf8);
    }

    fn skip_spaces(&mut self) -> usize {
        let spaces = self.rest().bytes().take_while(|b| is_space(*b)).count();
        self.at += spaces;
        spaces
    }

    fn read(&mut self, nodes: &[Node]) -> SqlResult<()> {
        let mut left = nodes;
        while let [node, ..] = left {
            if self.at == self.text.len() {
                break;
            }
            let is_first = left.len() == nodes.len();
            let can_skip = match node {
                Node::Action(action) => action.field != Field::Exact,
                _ => is_first,
            };
            if !self.is_exact && can_skip {
                self.skipped += self.skip_spaces() as i32;
            }
            match node {
                Node::Action(action) => {
                    self.field(action, left)?;
                    if !self.is_exact {
                        self.skipped = self.skip_spaces() as i32;
                    }
                }
                Node::Space(c) | Node::Separator(c) => self.separator(*c)?,
                Node::Text(c) => self.character(*c)?,
            }
            left = &left[1..];
        }
        if self.is_standard {
            if !left.is_empty() {
                return Err(bad("input string is too short for datetime format".into()));
            }
            self.skip_spaces();
            if self.at < self.text.len() {
                let message = "trailing characters remain in input string after datetime format";
                return Err(bad(message.into()));
            }
        }
        Ok(())
    }

    fn separator(&mut self, separator: char) -> SqlResult<()> {
        let Some(next) = self.next() else { return Ok(()) };
        if self.is_standard {
            if char::from(next) != separator {
                return Err(bad(format!("unmatched format separator \"{separator}\"")));
            }
            self.at += 1;
        } else if self.is_exact {
            self.skip_char();
        } else {
            // A separator of the format takes one of the spaces that were skipped, or one separator.
            self.skipped -= 1;
            if is_space(next) || is_separator(next) {
                self.at += 1;
                self.skipped += 1;
            }
        }
        Ok(())
    }

    fn character(&mut self, expected: char) -> SqlResult<()> {
        if !self.is_exact && self.skipped > 0 {
            self.skipped -= 1;
            return Ok(());
        }
        if self.is_exact && self.is_standard && !self.rest().starts_with(expected) {
            return Err(bad(format!("unmatched format character \"{expected}\"")));
        }
        self.skip_char();
        Ok(())
    }

    /// A number of some digits, or of all there are if a digit cannot follow it. It gives how many bytes it took.
    fn number(
        &mut self,
        place: Option<fn(&mut Values) -> &mut i32>,
        digits: usize,
        action: &Action,
        nodes: &[Node],
    ) -> SqlResult<usize> {
        const HINT: &str =
            "If your source string is not fixed-width, try using the \"FM\" modifier.";
        let (start, name) = (self.at, action.name);
        self.skip_spaces();
        let rest = self.rest();
        let copy = &rest[..rest.floor_char_boundary(digits)];
        let invalid = || bad(format!("invalid value \"{copy}\" for \"{name}\""));
        let value = if action.is_short || ends_number(nodes) {
            let (value, after) = datetime::whole_number(&self.text[start..]);
            self.at = self.text.len() - after.len();
            value
        } else {
            let there = rest.len();
            if there < digits {
                let message = format!("source string too short for \"{name}\" formatting field");
                return Err(bad(message)
                    .detail(format!("Field requires {digits} characters, but only {there} remain."))
                    .hint(HINT));
            }
            let (value, after) = datetime::whole_number(copy);
            let used = copy.len() - after.len();
            if used > 0 && used < digits {
                return Err(invalid()
                    .detail(format!(
                        "Field requires {digits} characters, but only {used} could be parsed."
                    ))
                    .hint(HINT));
            }
            self.at += used;
            value
        };
        if self.at == start {
            return Err(invalid().detail("Value must be an integer."));
        }
        let value = value.and_then(|v| i32::try_from(v).ok()).ok_or_else(|| {
            let message = format!("value for \"{name}\" in source string is out of range");
            SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message).detail(format!(
                "Value must be in the range {} to {}.",
                i32::MIN,
                i32::MAX
            ))
        })?;
        if let Some(place) = place {
            set(place(&mut self.values), value, action)?;
        }
        Ok(self.at - start)
    }

    /// Which of some names the text starts with. It does not matter how its letters are.
    fn name(&mut self, names: &[&str], action: &Action) -> SqlResult<i32> {
        let rest = self.rest();
        let found = if action.is_local {
            self.local_name(names)?
        } else {
            let is_it = |name: &&str| {
                rest.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name))
            };
            names.iter().position(is_it).map(|at| (at, names[at].len()))
        };
        let (at, length) = found.ok_or_else(|| {
            let word = rest.split([' ', '\t', '\n', '\r', '\x0b', '\x0c']).next();
            let (word, name) = (word.unwrap_or_default(), action.name);
            bad(format!("invalid value \"{word}\" for \"{name}\""))
                .detail("The given value did not match any of the allowed values for this field.")
        })?;
        self.at += length;
        Ok(at as i32)
    }

    /// The same with the letters of a collation, which can change how long a text is.
    fn local_name(&mut self, names: &[&str]) -> SqlResult<Option<(usize, usize)>> {
        let text = &self.text[self.at..];
        if let Some(at) = names.iter().position(|name| text.starts_with(name)) {
            return Ok(Some((at, names[at].len())));
        }
        let locale = collation::needed(self.s, self.collation, "upper() function")?;
        let folded = |text: &str| locale.lower(&locale.upper(text));
        let lower = folded(text);
        for (at, name) in names.iter().enumerate() {
            let name = folded(name);
            if !lower.starts_with(&name) {
                continue;
            }
            if lower.len() == name.len() {
                return Ok(Some((at, text.len())));
            }
            let is_name = |end: &usize| folded(&text[..*end]) == name;
            let ends = || text.char_indices().map(|(at, c)| at + c.len_utf8());
            // The same number of characters is the most likely.
            let same = ends().take(name.chars().count()).last().filter(is_name);
            if let Some(end) = same.or_else(|| ends().find(is_name)) {
                return Ok(Some((at, end)));
            }
        }
        Ok(None)
    }

    /// Skips the ending of an ordinal number.
    fn skip_ordinal(&mut self, action: &Action) {
        if action.ordinal.is_some() {
            self.skip_char();
            self.skip_char();
        }
    }

    fn field(&mut self, action: &Action, nodes: &[Node]) -> SqlResult<()> {
        let values = &mut self.values;
        if action.calendar != Calendar::None {
            if values.calendar == Calendar::None {
                values.calendar = action.calendar;
            } else if values.calendar != action.calendar {
                return Err(bad("invalid combination of date conventions".into()).hint(
                    "Do not mix Gregorian and ISO week date conventions in a formatting template.",
                ));
            }
        }
        match action.field {
            Field::Exact => self.is_exact = true,
            Field::Meridian(has_dots) => {
                let names = if has_dots { LONG_MERIDIANS } else { MERIDIANS };
                let value = self.plain_name(&names, action)?;
                set(&mut self.values.pm, value, action)?;
                self.values.is_12_hour = true;
            }
            Field::Era(has_dots) => {
                let value = self.plain_name(if has_dots { &LONG_ERAS } else { &ERAS }, action)?;
                set(&mut self.values.bc, value, action)?;
            }
            Field::Roman => {
                let value = self.plain_name(&ROMAN_MONTHS, action)?;
                set(&mut self.values.month, 12 - value, action)?;
            }
            Field::MonthName | Field::MonthShort => {
                let names =
                    MONTHS.map(|n| if action.field == Field::MonthName { n } else { &n[..3] });
                let value = self.name(&names, action)?;
                set(&mut self.values.month, value + 1, action)?;
            }
            Field::DayName | Field::DayShort => {
                let names = DAYS.map(|n| if action.field == Field::DayName { n } else { &n[..3] });
                let value = self.name(&names, action)?;
                set(&mut self.values.weekday, value, action)?;
                self.values.weekday += 1;
            }
            Field::Zone | Field::Offset | Field::ZoneHour | Field::ZoneMinute => {
                self.zone(action, nodes)?;
            }
            Field::YearWithComma => {
                self.year_with_comma(action)?;
                self.skip_ordinal(action);
            }
            _ => {
                self.digits(action, nodes)?;
                self.skip_ordinal(action);
            }
        }
        Ok(())
    }

    /// Which of some names the text starts with, that are the same in all languages.
    fn plain_name(&mut self, names: &[&str], action: &Action) -> SqlResult<i32> {
        self.name(names, &Action { is_local: false, ..*action })
    }

    fn digits(&mut self, action: &Action, nodes: &[Node]) -> SqlResult<()> {
        let width = action.name.len();
        let mut number = |place, digits| self.number(Some(place), digits, action, nodes);
        match action.field {
            Field::Hour12 => {
                number(|v| &mut v.hour, 2)?;
                self.values.is_12_hour = true;
            }
            Field::Hour24 => _ = number(|v| &mut v.hour, 2)?,
            Field::Minute => _ = number(|v| &mut v.minute, width)?,
            Field::Second => _ = number(|v| &mut v.second, width)?,
            Field::Milliseconds => {
                let length = number(|v| &mut v.millis, 3)?;
                scale(&mut self.values.millis, length, 3);
            }
            Field::Microseconds | Field::Fraction(_) => {
                let digits = if let Field::Fraction(digits) = action.field { digits } else { 6 };
                if action.field != Field::Microseconds {
                    self.values.precision = digits as i32;
                }
                let place: fn(&mut Values) -> &mut i32 = |v| &mut v.micros;
                let length = self.number(Some(place), digits as usize, action, nodes)?;
                scale(&mut self.values.micros, length, 6);
            }
            Field::SecondOfDay => _ = number(|v| &mut v.second_of_day, width)?,
            Field::Month => _ = number(|v| &mut v.month, width)?,
            Field::YearDay => _ = number(|v| &mut v.year_day, width)?,
            Field::IsoYearDay => _ = number(|v| &mut v.year_day, 3)?,
            Field::Day => _ = number(|v| &mut v.day, width)?,
            Field::Weekday => _ = number(|v| &mut v.weekday, width)?,
            Field::IsoWeekday => {
                number(|v| &mut v.weekday, 1)?;
                // From 1 for Monday to 1 for Sunday.
                let day = self.values.weekday.wrapping_add(1);
                self.values.weekday = if day > 7 { 1 } else { day };
            }
            Field::Week | Field::IsoWeek => _ = number(|v| &mut v.week, width)?,
            Field::Quarter => _ = self.number(None, width, action, nodes)?,
            Field::Century => _ = number(|v| &mut v.century, width)?,
            Field::MonthWeek => _ = number(|v| &mut v.month_week, width)?,
            Field::Julian => _ = number(|v| &mut v.julian, width)?,
            Field::Year(digits) | Field::IsoYear(digits) => {
                let length = number(|v| &mut v.year, width)?;
                if digits < 4 && length < 4 {
                    self.values.year = near_2020(self.values.year);
                }
                self.values.year_digits = digits;
            }
            _ => {}
        }
        Ok(())
    }

    fn year_with_comma(&mut self, action: &Action) -> SqlResult<()> {
        let rest = self.rest();
        let thousands = scan(rest, usize::MAX);
        let years = thousands.and_then(|(value, rest)| Some((value, rest.strip_prefix(',')?)));
        let years = years.and_then(|(value, rest)| Some((value, scan(rest, 3)?)));
        let (thousands, (years, after)) =
            years.ok_or_else(|| bad(format!("invalid value \"{rest}\" for \"Y,YYY\"")))?;
        let length = rest.len() - after.len();
        let year = thousands.checked_mul(1000).and_then(|t| years.checked_add(t));
        let year = year.ok_or_else(|| {
            let message = "value for \"Y,YYY\" in source string is out of range";
            SqlError::new(states::DATETIME_FIELD_OVERFLOW, message)
        })?;
        set(&mut self.values.year, year, action)?;
        self.values.year_digits = 4;
        self.at += length;
        Ok(())
    }

    fn zone(&mut self, action: &Action, nodes: &[Node]) -> SqlResult<()> {
        if action.field == Field::Zone {
            let text = &self.text[self.at..];
            if let Some((length, zone)) = decode_abbreviation_prefix(self.s, text)? {
                self.values.zone = Some(match zone {
                    ZoneName::Fixed(east) => Zone::Fixed(east),
                    ZoneName::Dynamic(of) | ZoneName::Zone(of) => {
                        Zone::Dynamic(text[..length].to_owned(), of)
                    }
                });
                self.values.zone_sign = 0;
                self.at += length;
                return Ok(());
            }
            if text.starts_with(|c: char| c.is_ascii_alphabetic()) {
                return Err(bad(format!("invalid value \"{text}\" for \"{}\"", action.name))
                    .detail("Time zone abbreviation is not recognized."));
            }
        }
        if action.field == Field::ZoneMinute {
            if self.values.zone_sign == 0 {
                self.values.zone_sign = 1;
            }
            self.number(Some(|v| &mut v.zone_minute), 2, action, nodes)?;
            return Ok(());
        }
        self.values.zone_sign = match self.next() {
            Some(sign @ (b'+' | b'-' | b' ')) => {
                self.at += 1;
                if sign == b'-' { -1 } else { 1 }
            }
            // A sign can have been taken as a separator of the format.
            _ if self.skipped > 0 && self.at > 0 && self.text.as_bytes()[self.at - 1] == b'-' => -1,
            _ => 1,
        };
        self.number(Some(|v| &mut v.zone_hour), 2, action, nodes)?;
        if action.field != Field::ZoneHour && self.next() == Some(b':') {
            self.at += 1;
            self.number(Some(|v| &mut v.zone_minute), 2, action, nodes)?;
        }
        Ok(())
    }
}

/// Takes a number with fewer digits than its field as the first ones of it.
fn scale(value: &mut i32, length: usize, digits: u32) {
    let missing = digits.saturating_sub(length as u32);
    *value = value.wrapping_mul(10i32.pow(missing));
}

/// Reads a text with a format.
pub fn read(
    s: &mut Session,
    collation: Oid,
    text: &str,
    nodes: &[Node],
    is_standard: bool,
) -> SqlResult<Moment> {
    let values = Values::default();
    let mut reader = Reader {
        s,
        collation,
        text,
        at: 0,
        values,
        is_standard,
        is_exact: is_standard,
        skipped: 0,
    };
    reader.read(nodes)?;
    let mut values = reader.values;
    let precision = values.precision;
    let (tm, west) = values.moment(text)?;
    Ok(Moment { tm, west, precision, contents: Contents::of(nodes) })
}

impl Values {
    /// The date and the hour of the fields.
    fn moment(&mut self, text: &str) -> SqlResult<(Tm, Option<i32>)> {
        let fail = |fault: Fault| fault.error(text, "timestamp");
        let overflow = || fail(Fault::Field);
        let mut tm = Tm { month: 1, day: 1, ..Tm::default() };
        self.put_hour(&mut tm)?;
        let mut have = 0;
        if self.put_year(&mut tm).ok_or_else(overflow)? {
            have |= field::YEAR;
        }
        self.put_weeks(&mut tm, &mut have).ok_or_else(overflow)?;
        if self.day != 0 {
            tm.day = self.day;
            have |= field::DAY;
        }
        if self.month != 0 {
            tm.month = self.month;
            have |= field::MONTH;
        }
        if self.year_day != 0 && (tm.month <= 1 || tm.day <= 1) {
            self.put_year_day(&mut tm, &mut have)?;
        }
        let micros = self.millis.checked_mul(1000).ok_or_else(overflow)?;
        tm.micros = micros.wrapping_add(self.micros);
        if have != 0 {
            validate_date(have, (true, false, false), &mut tm).map_err(|_| overflow())?;
        }
        let is_time = (0..24).contains(&tm.hour)
            && (0..60).contains(&tm.minute)
            && (0..60).contains(&tm.second)
            && (0..1_000_000).contains(&tm.micros);
        if !is_time {
            return Err(overflow());
        }
        if self.zone_sign != 0 {
            let is_zone = (0..=MAX_ZONE_HOURS).contains(&self.zone_hour)
                && (0..60).contains(&self.zone_minute);
            if !is_zone {
                return Err(fail(Fault::Displacement));
            }
            let distance = (self.zone_hour * 60 + self.zone_minute) * 60;
            return Ok((tm, Some(-distance * self.zone_sign)));
        }
        let west = match &self.zone {
            Some(Zone::Fixed(east)) => Some(-east),
            Some(Zone::Dynamic(word, zone)) => Some(abbreviation_offset(&mut tm, word, zone)),
            None => None,
        };
        Ok((tm, west))
    }

    fn put_hour(&self, tm: &mut Tm) -> SqlResult<()> {
        let day = self.second_of_day;
        (tm.hour, tm.minute, tm.second) = (day / 3600, day % 3600 / 60, day % 60);
        if self.second != 0 {
            tm.second = self.second;
        }
        if self.minute != 0 {
            tm.minute = self.minute;
        }
        if self.hour != 0 {
            tm.hour = self.hour;
        }
        if self.is_12_hour {
            if !(1..=12).contains(&tm.hour) {
                let hour = tm.hour;
                return Err(bad(format!("hour \"{hour}\" is invalid for the 12-hour clock"))
                    .hint("Use the 24-hour clock, or give an hour between 1 and 12."));
            }
            tm.hour = tm.hour % 12 + if self.pm != 0 { 12 } else { 0 };
        }
        Ok(())
    }

    /// Puts the year, and says if there is one. It is `None` if it does not fit.
    fn put_year(&mut self, tm: &mut Tm) -> Option<bool> {
        if self.year == 0 && self.century == 0 {
            return Some(false);
        }
        let uses_century = self.century != 0 && (self.year == 0 || self.year_digits <= 2);
        if uses_century && self.bc != 0 {
            self.century = self.century.wrapping_neg();
        }
        let century = self.century;
        if self.year == 0 {
            // The first year of the century, 2001 for the 21st and 600 BC for the 6th before Christ.
            let before = if century >= 0 { century - 1 } else { century };
            tm.year = before.checked_mul(100)?.checked_add(1)?;
        } else if uses_century {
            let year = self.year % 100;
            tm.year = match year {
                0 => century.wrapping_mul(100).wrapping_add(i32::from(century < 0)),
                _ if century >= 0 => (century - 1).checked_mul(100)?.checked_add(year)?,
                _ => (century + 1).checked_mul(100)?.checked_sub(year)?.checked_add(1)?,
            };
        } else {
            tm.year = if self.bc != 0 { self.year.wrapping_neg() } else { self.year };
            if tm.year < 0 {
                tm.year += 1;
            }
        }
        Some(true)
    }

    /// Puts the dates of the Julian day and of the weeks. It is `None` if they do not fit.
    fn put_weeks(&mut self, tm: &mut Tm, have: &mut u32) -> Option<()> {
        if self.julian != 0 {
            tm.set_date(self.julian);
            *have |= field::DATE;
        }
        let first_day = |week: i32| week.checked_sub(1)?.checked_mul(7)?.checked_add(1);
        if self.week != 0 {
            if self.calendar == Calendar::IsoWeek {
                let day = match self.weekday {
                    0 => 0,
                    day if day > 1 => day - 2,
                    _ => 6,
                };
                tm.set_date(week_day(tm.year, self.week).wrapping_add(day));
                *have |= field::DATE;
            } else {
                self.year_day = first_day(self.week)?;
            }
        }
        if self.month_week != 0 {
            self.day = first_day(self.month_week)?;
        }
        Some(())
    }

    fn put_year_day(&self, tm: &mut Tm, have: &mut u32) -> SqlResult<()> {
        if tm.year == 0 && self.bc == 0 {
            let message = "cannot calculate day of year without year information";
            return Err(bad(message.into()));
        }
        if self.calendar == Calendar::IsoWeek {
            tm.set_date((week_day(tm.year, 1) - 1).wrapping_add(self.year_day));
            *have |= field::DATE;
            return Ok(());
        }
        let (mut month, mut before) = (1, 0);
        while month <= 12 && self.year_day > before + days_in_month(tm.year, month) {
            before += days_in_month(tm.year, month);
            month += 1;
        }
        if tm.month <= 1 {
            tm.month = month;
        }
        if tm.day <= 1 {
            tm.day = self.year_day - before;
        }
        *have |= field::MONTH | field::DAY;
        Ok(())
    }
}
