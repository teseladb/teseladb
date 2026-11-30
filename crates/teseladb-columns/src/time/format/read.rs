//! A text read by the items of a pattern into the fields it gives.

use std::borrow::Borrow;

use super::{Fixed, Item, Numeric, ParseError, Parsed, StrftimeItems, scan};
use crate::time::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Weekday};

/// The days of the week as `%w` counts them, from Sunday as 0.
const FROM_SUNDAY: [Weekday; 7] = [
    Weekday::Sun,
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
];

/// Reads a text by the items of a pattern and keeps in `parsed` the fields it gives.
///
/// # Errors
///
/// Says why when the text does not fit the pattern, when a field is read twice with two values, or when the
/// pattern has a specifier there is not.
pub fn parse<'a, I, B>(parsed: &mut Parsed, text: &str, items: I) -> Result<(), ParseError>
where
    I: Iterator<Item = B>,
    B: Borrow<Item<'a>>,
{
    if read(parsed, text, items)?.is_empty() { Ok(()) } else { Err(ParseError::TooLong) }
}

/// Reads the items one after another and gives the text that is left.
fn read<'a, 't, I, B>(
    parsed: &mut Parsed,
    mut text: &'t str,
    items: I,
) -> Result<&'t str, ParseError>
where
    I: Iterator<Item = B>,
    B: Borrow<Item<'a>>,
{
    for item in items {
        text = match *item.borrow() {
            Item::Literal(literal) => match text.strip_prefix(literal) {
                Some(rest) => rest,
                None if text.len() < literal.len() => return Err(ParseError::TooShort),
                None => return Err(ParseError::Invalid),
            },
            Item::Space(_) => text.trim_start(),
            Item::Numeric(part, _) => number(parsed, text.trim_start(), part)?,
            Item::Fixed(part) => fixed(parsed, text, part)?,
            Item::Error => return Err(ParseError::BadFormat),
        };
    }
    Ok(text)
}

/// Reads a number and keeps it as the field it is.
fn number<'t>(parsed: &mut Parsed, text: &'t str, part: Numeric) -> Result<&'t str, ParseError> {
    type Setter = fn(&mut Parsed, i64) -> Result<(), ParseError>;
    let (width, set): (usize, Setter) = match part {
        Numeric::Year => (4, Parsed::set_year),
        Numeric::YearDiv100 => (2, Parsed::set_year_div_100),
        Numeric::YearMod100 => (2, Parsed::set_year_mod_100),
        Numeric::IsoYear => (4, Parsed::set_isoyear),
        Numeric::IsoYearMod100 => (2, Parsed::set_isoyear_mod_100),
        Numeric::Quarter => (1, Parsed::set_quarter),
        Numeric::Month => (2, Parsed::set_month),
        Numeric::Day => (2, Parsed::set_day),
        Numeric::WeekFromSun => (2, Parsed::set_week_from_sun),
        Numeric::WeekFromMon => (2, Parsed::set_week_from_mon),
        Numeric::IsoWeek => (2, Parsed::set_isoweek),
        Numeric::NumDaysFromSun => (1, |parsed, value| {
            let day = usize::try_from(value).ok().and_then(|value| FROM_SUNDAY.get(value));
            parsed.set_weekday(*day.ok_or(ParseError::OutOfRange)?)
        }),
        Numeric::WeekdayFromMon => (1, |parsed, value| match value {
            // Monday is 1 and Sunday is 7, which from Sunday is the day 0.
            1..=7 => parsed.set_weekday(FROM_SUNDAY[(value % 7) as usize]),
            _ => Err(ParseError::OutOfRange),
        }),
        Numeric::Ordinal => (3, Parsed::set_ordinal),
        Numeric::Hour => (2, Parsed::set_hour),
        Numeric::Hour12 => (2, Parsed::set_hour12),
        Numeric::Minute => (2, Parsed::set_minute),
        Numeric::Second => (2, Parsed::set_second),
        Numeric::Nanosecond => (9, Parsed::set_nanosecond),
        Numeric::Timestamp => (usize::MAX, Parsed::set_timestamp),
    };
    // A year may have a sign, and with one it has as many digits as it is written with.
    let signed = matches!(part, Numeric::Year | Numeric::IsoYear);
    let (value, rest) = match text.as_bytes().first() {
        Some(b'-') if signed => {
            let (value, rest) = scan::number(&text[1..], 1, usize::MAX)?;
            (0_i64.checked_sub(value).ok_or(ParseError::OutOfRange)?, rest)
        }
        Some(b'+') if signed => scan::number(&text[1..], 1, usize::MAX)?,
        _ => scan::number(text, 1, width)?,
    };
    set(parsed, value)?;
    Ok(rest)
}

/// Reads a part that has its own way of being written.
fn fixed<'t>(parsed: &mut Parsed, text: &'t str, part: Fixed) -> Result<&'t str, ParseError> {
    match part {
        Fixed::ShortMonthName | Fixed::LongMonthName => {
            let (month, rest) = scan::month0(text, part == Fixed::LongMonthName)?;
            parsed.set_month(i64::from(month) + 1)?;
            Ok(rest)
        }
        Fixed::ShortWeekdayName | Fixed::LongWeekdayName => {
            let (day, rest) = scan::weekday(text, part == Fixed::LongWeekdayName)?;
            parsed.set_weekday(day)?;
            Ok(rest)
        }
        Fixed::LowerAmPm | Fixed::UpperAmPm => {
            let afternoon = match text.as_bytes() {
                // With its sixth bit set an ASCII capital is its small letter.
                [first, second, ..] => match (first | 32, second | 32) {
                    (b'a', b'm') => false,
                    (b'p', b'm') => true,
                    _ => return Err(ParseError::Invalid),
                },
                _ => return Err(ParseError::TooShort),
            };
            parsed.set_ampm(afternoon)?;
            Ok(&text[2..])
        }
        Fixed::Nanosecond | Fixed::Nanosecond3 | Fixed::Nanosecond6 | Fixed::Nanosecond9 => {
            // Without its point the fraction is not there, and that is no error.
            let Some(digits) = text.strip_prefix('.') else { return Ok(text) };
            let (nanos, rest) = match part {
                Fixed::Nanosecond => scan::nanosecond(digits)?,
                Fixed::Nanosecond3 => scan::nanosecond_fixed(digits, 3)?,
                Fixed::Nanosecond6 => scan::nanosecond_fixed(digits, 6)?,
                _ => scan::nanosecond_fixed(digits, 9)?,
            };
            parsed.set_nanosecond(nanos)?;
            Ok(rest)
        }
        Fixed::Nanosecond3NoDot | Fixed::Nanosecond6NoDot | Fixed::Nanosecond9NoDot => {
            let digits = match part {
                Fixed::Nanosecond3NoDot => 3,
                Fixed::Nanosecond6NoDot => 6,
                _ => 9,
            };
            let (nanos, rest) = scan::nanosecond_fixed(text, digits)?;
            parsed.set_nanosecond(nanos)?;
            Ok(rest)
        }
        Fixed::TimezoneName => Ok(text.trim_start_matches(|letter: char| !letter.is_whitespace())),
        Fixed::TimezoneOffsetColon
        | Fixed::TimezoneOffsetDoubleColon
        | Fixed::TimezoneOffsetTripleColon
        | Fixed::TimezoneOffset
        | Fixed::TimezoneOffsetColonZ
        | Fixed::TimezoneOffsetZ
        | Fixed::TimezoneOffsetPermissive => {
            let zulu = matches!(
                part,
                Fixed::TimezoneOffsetColonZ
                    | Fixed::TimezoneOffsetZ
                    | Fixed::TimezoneOffsetPermissive
            );
            let (seconds, rest) =
                scan::offset(text.trim_start(), zulu, part == Fixed::TimezoneOffsetPermissive)?;
            parsed.set_offset(i64::from(seconds))?;
            Ok(rest)
        }
        Fixed::RFC3339 => internet(parsed, text),
        Fixed::RFC2822 => Err(ParseError::BadFormat),
    }
}

/// Reads the date and time of `%+`: `%Y-%m-%d`, a `T` or a space, `%H:%M:%S%.f` and an offset, `Z` or `UTC`,
/// with white space let in before each mark and before the zone.
fn internet<'t>(parsed: &mut Parsed, text: &'t str) -> Result<&'t str, ParseError> {
    const DATE: [Item<'static>; 7] = [
        Item::Numeric(Numeric::Year, super::Pad::Zero),
        Item::Space(""),
        Item::Literal("-"),
        Item::Numeric(Numeric::Month, super::Pad::Zero),
        Item::Space(""),
        Item::Literal("-"),
        Item::Numeric(Numeric::Day, super::Pad::Zero),
    ];
    const TIME: [Item<'static>; 9] = [
        Item::Numeric(Numeric::Hour, super::Pad::Zero),
        Item::Space(""),
        Item::Literal(":"),
        Item::Numeric(Numeric::Minute, super::Pad::Zero),
        Item::Space(""),
        Item::Literal(":"),
        Item::Numeric(Numeric::Second, super::Pad::Zero),
        Item::Fixed(Fixed::Nanosecond),
        Item::Space(""),
    ];
    let text = read(parsed, text, DATE.iter())?;
    let text = match text.as_bytes().first() {
        Some(b'T' | b't' | b' ') => &text[1..],
        Some(_) => return Err(ParseError::Invalid),
        None => return Err(ParseError::TooShort),
    };
    let text = read(parsed, text, TIME.iter())?.trim_start();
    let (seconds, rest) = match text.as_bytes() {
        [u, t, c, ..] if [*u, *t, *c].eq_ignore_ascii_case(b"utc") => (0, &text[3..]),
        _ => scan::offset(text, true, false)?,
    };
    parsed.set_offset(i64::from(seconds))?;
    Ok(rest)
}

impl NaiveDate {
    /// The date a text is by a pattern.
    ///
    /// # Errors
    ///
    /// Says why when the text does not fit the pattern or its fields do not fix one date.
    pub fn parse_from_str(text: &str, pattern: &str) -> Result<Self, ParseError> {
        let mut parsed = Parsed::new();
        parse(&mut parsed, text, StrftimeItems::new(pattern))?;
        parsed.to_naive_date()
    }
}

impl NaiveTime {
    /// The time of day a text is by a pattern.
    ///
    /// # Errors
    ///
    /// Says why when the text does not fit the pattern or its fields do not fix one time.
    pub fn parse_from_str(text: &str, pattern: &str) -> Result<Self, ParseError> {
        let mut parsed = Parsed::new();
        parse(&mut parsed, text, StrftimeItems::new(pattern))?;
        parsed.to_naive_time()
    }
}

impl NaiveDateTime {
    /// The date and time a text is by a pattern. An offset in the text is read and does not move the time.
    ///
    /// # Errors
    ///
    /// Says why when the text does not fit the pattern or its fields do not fix one date and time.
    pub fn parse_from_str(text: &str, pattern: &str) -> Result<Self, ParseError> {
        let mut parsed = Parsed::new();
        parse(&mut parsed, text, StrftimeItems::new(pattern))?;
        parsed.to_naive_datetime_with_offset(0)
    }
}

/// A date and time written as `2020-01-02T03:04:05`, with a fraction of a second or without.
impl std::str::FromStr for NaiveDateTime {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, ParseError> {
        Self::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
    }
}

impl DateTime<FixedOffset> {
    /// The instant a text is by a pattern that reads its offset, or its count of seconds from 1970.
    ///
    /// # Errors
    ///
    /// Says why when the text does not fit the pattern or its fields do not fix one instant.
    pub fn parse_from_str(text: &str, pattern: &str) -> Result<Self, ParseError> {
        let mut parsed = Parsed::new();
        parse(&mut parsed, text, StrftimeItems::new(pattern))?;
        parsed.to_datetime()
    }
}
