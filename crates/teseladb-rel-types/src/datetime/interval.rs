//! Intervals from their text.

use teseladb_rel_core::Session;

use super::decode::TimeOfDay;
use super::fields::{Field, FieldKind, Read, fraction, small_number, split, whole_number};
use super::tokens::{date_token, interval_token};
use super::{
    DAY, Fault, HOUR, Interval, IntervalStyle, MINUTE, SECOND, Special, Token, Unit, field,
    settings,
};
use crate::float::text::read_double;

/// The parts that the modifier of an interval keeps.
pub mod range {
    use super::field;

    /// All of them.
    pub const ALL: u32 = 0x7fff;
    /// `HOUR TO MINUTE`.
    pub const HOUR_TO_MINUTE: u32 = field::HOUR | field::MINUTE;
    /// `DAY TO MINUTE`.
    pub const DAY_TO_MINUTE: u32 = field::DAY | HOUR_TO_MINUTE;
    /// `DAY TO HOUR`.
    pub const DAY_TO_HOUR: u32 = field::DAY | field::HOUR;
    /// `YEAR TO MONTH`.
    pub const YEAR_TO_MONTH: u32 = field::YEAR | field::MONTH;
    /// `MINUTE TO SECOND`.
    pub const MINUTE_TO_SECOND: u32 = field::MINUTE | field::SECOND;
}

/// The sums of the parts, which stay apart until the end.
#[derive(Default)]
struct Sums {
    micros: i64,
    days: i32,
    months: i32,
    years: i32,
}

/// Adds a product, or fails if it is too large.
fn add_product<T>(sum: &mut T, product: Option<T>, add: impl Fn(&T, T) -> Option<T>) -> Read<()> {
    *sum = product.and_then(|p| add(sum, p)).ok_or(Fault::Field)?;
    Ok(())
}

impl Sums {
    fn micros_fraction(&mut self, fraction: f64, scale: i64) -> Read<()> {
        let value = fraction * scale as f64;
        let mut whole = value as i64;
        let rest = value - whole as f64;
        if rest > 0.5 {
            whole += 1;
        } else if rest < -0.5 {
            whole -= 1;
        }
        add_product(&mut self.micros, Some(whole), |a, b| a.checked_add(b))
    }

    fn micros(&mut self, value: i64, fraction: f64, scale: i64) -> Read<()> {
        add_product(&mut self.micros, value.checked_mul(scale), |a, b| a.checked_add(b))?;
        self.micros_fraction(fraction, scale)
    }

    fn days_fraction(&mut self, fraction: f64, scale: i32) -> Read<()> {
        let value = fraction * f64::from(scale);
        let whole = value as i32;
        add_product(&mut self.days, Some(whole), |a, b| a.checked_add(b))?;
        self.micros_fraction(value - f64::from(whole), DAY)
    }

    fn days(&mut self, value: i64, scale: i32) -> Read<()> {
        let days = i32::try_from(value).ok().and_then(|v| v.checked_mul(scale));
        add_product(&mut self.days, days, |a, b| a.checked_add(b))
    }

    fn months(&mut self, value: i64) -> Read<()> {
        add_product(&mut self.months, i32::try_from(value).ok(), |a, b| a.checked_add(b))
    }

    fn years(&mut self, value: i64, fraction: f64, scale: i32) -> Read<()> {
        let years = i32::try_from(value).ok().and_then(|v| v.checked_mul(scale));
        add_product(&mut self.years, years, |a, b| a.checked_add(b))?;
        let months = (fraction * f64::from(scale) * 12.0).round_ties_even() as i32;
        add_product(&mut self.months, Some(months), |a, b| a.checked_add(b))
    }

    /// Adds a number of a unit and says which part it is.
    fn add(&mut self, unit: Unit, value: i64, fraction: f64) -> Read<u32> {
        match unit {
            Unit::Microsecond => self.micros(value, fraction, 1)?,
            Unit::Millisecond => self.micros(value, fraction, 1000)?,
            Unit::Second => self.micros(value, fraction, SECOND)?,
            Unit::Minute => self.micros(value, fraction, MINUTE)?,
            Unit::Hour => self.micros(value, fraction, HOUR)?,
            Unit::Day => {
                self.days(value, 1)?;
                self.micros_fraction(fraction, DAY)?;
            }
            Unit::Week => {
                self.days(value, 7)?;
                self.days_fraction(fraction, 7)?;
            }
            Unit::Month => {
                self.months(value)?;
                self.days_fraction(fraction, 30)?;
            }
            Unit::Year => self.years(value, fraction, 1)?,
            Unit::Decade => self.years(value, fraction, 10)?,
            Unit::Century => self.years(value, fraction, 100)?,
            Unit::Millennium => self.years(value, fraction, 1000)?,
            _ => return Err(Fault::Format),
        }
        Ok(match unit {
            Unit::Microsecond => field::MICROSECOND,
            Unit::Millisecond => field::MILLISECOND,
            Unit::Second if fraction == 0.0 => field::SECOND,
            Unit::Second => field::SECONDS,
            Unit::Minute => field::MINUTE,
            Unit::Hour => field::HOUR,
            Unit::Day => field::DAY,
            Unit::Week => field::WEEK,
            Unit::Month => field::MONTH,
            Unit::Year => field::YEAR,
            Unit::Decade => field::DECADE,
            Unit::Century => field::CENTURY,
            _ => field::MILLENNIUM,
        })
    }

    fn time(&mut self, text: &str, range: u32) -> Read<()> {
        let time = TimeOfDay::parse(text, range == range::MINUTE_TO_SECOND)?;
        self.micros = time.micros.into();
        for (value, scale) in
            [(time.hours, HOUR), (time.minutes.into(), MINUTE), (time.seconds.into(), SECOND)]
        {
            add_product(&mut self.micros, value.checked_mul(scale), |a, b| a.checked_add(b))?;
        }
        Ok(())
    }

    fn negate(&mut self) -> Read<()> {
        self.micros = self.micros.checked_neg().ok_or(Fault::Field)?;
        for part in [&mut self.days, &mut self.months, &mut self.years] {
            *part = part.checked_neg().ok_or(Fault::Field)?;
        }
        Ok(())
    }
}

/// An interval of a text, before the parts of its modifier are applied. `None` is that the years are too many for its
/// months.
pub fn decode_interval(s: &mut Session, text: &str, range: u32) -> Read<Option<Interval>> {
    let is_standard = settings(s)?.interval_style == IntervalStyle::Standard;
    let fields = split(text, 256);
    let decoded = match fields {
        Ok(fields) => decode_fields(&fields, range, is_standard),
        Err(fault) => Err(fault),
    };
    let decoded = match decoded {
        Err(Fault::Format) => decode_iso(text).map(Ok),
        decoded => decoded,
    };
    let sums = match decoded {
        Ok(Ok(sums)) => sums,
        Ok(Err(special)) => return Ok(Some(special)),
        Err(Fault::Field) => return Err(Fault::Interval),
        Err(fault) => return Err(fault),
    };
    let months = i64::from(sums.years) * 12 + i64::from(sums.months);
    Ok(i32::try_from(months).ok().map(|months| Interval {
        time: sums.micros,
        days: sums.days,
        months,
    }))
}

/// What a number without a unit is.
enum Of {
    /// The last part of the modifier.
    Any,
    /// The unit that follows it.
    Unit(Unit),
    /// Nothing, because the word that follows it is not a unit.
    Nothing,
}

/// The last part of a modifier.
fn last_of(range: u32) -> Unit {
    match range {
        field::YEAR => Unit::Year,
        field::MONTH | range::YEAR_TO_MONTH => Unit::Month,
        field::DAY => Unit::Day,
        field::HOUR | range::DAY_TO_HOUR => Unit::Hour,
        field::MINUTE | range::HOUR_TO_MINUTE | range::DAY_TO_MINUTE => Unit::Minute,
        _ => Unit::Second,
    }
}

/// The parts of a list of numbers and units, from the last to the first, or an infinite interval.
fn decode_fields(fields: &[Field], range: u32, is_standard: bool) -> Read<Result<Sums, Interval>> {
    let mut sums = Sums::default();
    let (mut have, mut of, mut needs_number) = (0, Of::Any, false);
    let (mut is_before, mut special) = (false, None);
    // In the standard a sign at the start is of all the parts that have none.
    let is_negative = is_standard
        && fields.first().is_some_and(|f| f.1.starts_with('-'))
        && !fields[1..].iter().any(|f| f.1.starts_with(['-', '+']));
    for (at, (kind, text)) in fields.iter().enumerate().rev() {
        let is_last = at == fields.len() - 1;
        let mask = match kind {
            FieldKind::Word | FieldKind::Special => {
                if needs_number {
                    return Err(Fault::Format);
                }
                match interval_token(text).or_else(|| date_token(text)) {
                    Some(Token::Ignored) => {
                        of = Of::Any;
                        continue;
                    }
                    Some(Token::Unit(unit)) => {
                        (of, needs_number) = (Of::Unit(unit), true);
                        0
                    }
                    Some(Token::Ago) if is_last => {
                        (is_before, of) = (true, Of::Nothing);
                        0
                    }
                    Some(Token::Reserved(word @ (Special::Late | Special::Early))) if is_last => {
                        let is_late = word == Special::Late;
                        special = Some(if is_late { Interval::LATE } else { Interval::EARLY });
                        of = Of::Nothing;
                        field::DATE | field::TIME
                    }
                    _ => return Err(Fault::Format),
                }
            }
            FieldKind::Time => {
                sums.time(text, range)?;
                sums.apply_sign(is_negative);
                (of, needs_number) = (Of::Unit(Unit::Day), false);
                field::TIME
            }
            FieldKind::Zone if text.contains(':') && sums.time(&text[1..], range).is_ok() => {
                if text.starts_with('-') {
                    sums.micros = -sums.micros;
                }
                sums.apply_sign(is_negative);
                (of, needs_number) = (Of::Unit(Unit::Day), false);
                field::TIME
            }
            FieldKind::Zone | FieldKind::Date | FieldKind::Number => {
                let unit = match of {
                    Of::Any => last_of(range),
                    Of::Unit(unit) => unit,
                    Of::Nothing => return number_error(text),
                };
                let (unit, value, fraction) = number(text, unit, is_negative)?;
                let mask = sums.add(unit, value, fraction)?;
                // What is before the hours is the days.
                of = Of::Unit(if unit == Unit::Hour { Unit::Day } else { unit });
                needs_number = false;
                mask
            }
        };
        if have & mask != 0 {
            return Err(Fault::Format);
        }
        have |= mask;
    }
    if have == 0 || needs_number {
        return Err(Fault::Format);
    }
    if is_before {
        sums.negate()?;
    }
    if let Some(special) = special {
        return Ok(Err(if is_before { flip(special) } else { special }));
    }
    Ok(Ok(sums))
}

/// `ago` goes last, so it is never with a word that also has to.
fn flip(special: Interval) -> Interval {
    if special == Interval::LATE { Interval::EARLY } else { Interval::LATE }
}

/// The failure of a number that has no unit: first what is wrong in the number.
fn number_error(text: &str) -> Read<Result<Sums, Interval>> {
    number(text, Unit::Second, false)?;
    Err(Fault::Format)
}

impl Sums {
    fn apply_sign(&mut self, is_negative: bool) {
        if is_negative && self.micros > 0 {
            self.micros = -self.micros;
        }
    }
}

/// A number with its unit, its whole part and its decimals. `1-2` is a year and two months.
fn number(text: &str, unit: Unit, is_negative: bool) -> Read<(Unit, i64, f64)> {
    let (value, rest) = whole_number(text);
    let mut value = value.ok_or(Fault::Field)?;
    let (mut unit, mut decimals) = (unit, 0.0);
    let has_sign = text.starts_with('-');
    if let Some(rest) = rest.strip_prefix('-') {
        let (months, rest) = small_number(rest, Fault::Field)?;
        if !(0..12).contains(&months) {
            return Err(Fault::Field);
        }
        if !rest.is_empty() {
            return Err(Fault::Format);
        }
        let months = i64::from(if has_sign { -months } else { months });
        value = value.checked_mul(12).and_then(|v| v.checked_add(months)).ok_or(Fault::Field)?;
        unit = Unit::Month;
    } else if rest.starts_with('.') {
        decimals = fraction(rest)?;
        if has_sign {
            decimals = -decimals;
        }
    } else if !rest.is_empty() {
        return Err(Fault::Format);
    }
    if is_negative {
        (value, decimals) = (-value.saturating_abs(), -decimals.abs());
    }
    Ok((unit, value, decimals))
}

/// A number of ISO 8601: its whole part, its decimals and what follows it.
fn iso_number(text: &str) -> Read<(i64, f64, &str)> {
    if !text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '.')) {
        return Err(Fault::Format);
    }
    let (value, rest) = read_double(text).ok_or(Fault::Format)?;
    if value.is_nan() || !(-1.0e15..=1.0e15).contains(&value) {
        return Err(Fault::Field);
    }
    let whole = value.trunc() as i64;
    Ok((whole, value - whole as f64, rest))
}

/// How many digits a field starts with.
fn width(text: &str) -> usize {
    let text = text.strip_prefix('-').unwrap_or(text);
    text.bytes().take_while(u8::is_ascii_digit).count()
}

/// An interval of ISO 8601, with units after its numbers (`P1Y2M`) or with the shape of a date (`P0001-02-03T04:05:06`).
fn decode_iso(text: &str) -> Read<Sums> {
    let mut sums = Sums::default();
    let mut rest = text.strip_prefix('P').filter(|t| !t.is_empty()).ok_or(Fault::Format)?;
    let (mut is_date, mut has_field) = (true, false);
    while !rest.is_empty() {
        if let Some(time) = rest.strip_prefix('T') {
            (rest, is_date, has_field) = (time, false, false);
            continue;
        }
        let start = rest;
        let (value, fraction, after) = iso_number(rest)?;
        let mut letters = after.chars();
        let letter = letters.next();
        let unit = match (letter, is_date) {
            (Some('Y'), true) => Unit::Year,
            (Some('M'), true) => Unit::Month,
            (Some('W'), true) => Unit::Week,
            (Some('D'), true) => Unit::Day,
            (Some('H'), false) => Unit::Hour,
            (Some('M'), false) => Unit::Minute,
            (Some('S'), false) => Unit::Second,
            (Some('T' | '-') | None, true) => {
                if width(start) == 8 && !has_field && letter != Some('-') {
                    sums.add(Unit::Year, value / 10_000, 0.0)?;
                    sums.add(Unit::Month, value / 100 % 100, 0.0)?;
                    sums.add(Unit::Day, value % 100, fraction)?;
                    rest = after;
                } else if has_field {
                    return Err(Fault::Format);
                } else {
                    let units = [Unit::Year, Unit::Month, Unit::Day];
                    rest = decode_list(&mut sums, start, '-', units)?;
                    if !rest.is_empty() && !rest.starts_with('T') {
                        return Err(Fault::Format);
                    }
                }
                continue;
            }
            (None, false) if width(start) == 6 && !has_field => {
                sums.add(Unit::Hour, value / 10_000, 0.0)?;
                sums.add(Unit::Minute, value / 100 % 100, 0.0)?;
                sums.add(Unit::Second, value % 100, 0.0)?;
                sums.micros_fraction(fraction, 1)?;
                return Ok(sums);
            }
            (Some(':') | None, false) if !has_field => {
                let units = [Unit::Hour, Unit::Minute, Unit::Second];
                return match decode_list(&mut sums, start, ':', units)? {
                    "" => Ok(sums),
                    _ => Err(Fault::Format),
                };
            }
            _ => return Err(Fault::Format),
        };
        sums.add(unit, value, fraction)?;
        (rest, has_field) = (letters.as_str(), true);
    }
    Ok(sums)
}

/// Numbers with a mark between them, one for each unit until the text ends, and what follows them.
fn decode_list<'a>(sums: &mut Sums, text: &'a str, mark: char, units: [Unit; 3]) -> Read<&'a str> {
    let mut rest = text;
    for (at, unit) in units.into_iter().enumerate() {
        if at > 0 {
            match rest.strip_prefix(mark) {
                Some(after) => rest = after,
                None => break,
            }
        }
        let (value, fraction, after) = iso_number(rest)?;
        sums.add(unit, value, fraction)?;
        rest = after;
    }
    Ok(rest)
}
