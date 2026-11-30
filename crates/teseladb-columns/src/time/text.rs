//! An instant read from its text of RFC 3339.

use std::fmt;

use super::{DateTime, FixedOffset, NaiveDate, NaiveTime};

/// Why a text is not an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParseError {
    /// A field has a value its calendar, its clock or its zone does not have.
    OutOfRange,
    /// A character is not one its place takes.
    Invalid,
    /// The text ends before the instant does.
    TooShort,
    /// The text goes on after the instant.
    TooLong,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "input is out of range",
            Self::Invalid => "input contains invalid characters",
            Self::TooShort => "premature end of input",
            Self::TooLong => "trailing input",
        })
    }
}

impl std::error::Error for ParseError {}

/// The bytes of a date and a time to the second: `0000-00-00T00:00:00`.
const TO_THE_SECOND: usize = 19;
/// The digits of a fraction that a nanosecond tells apart.
const NANOSECOND_DIGITS: usize = 9;
const NANOSECONDS_OF_SECOND: u32 = 1_000_000_000;
/// The minus sign of the typographers, U+2212, in UTF-8.
const MINUS_SIGN: [u8; 3] = [0xe2, 0x88, 0x92];

/// The number two digits at a place are. The place is within the text.
fn two_digits(text: &[u8], at: usize) -> Result<u32, ParseError> {
    let (tens, units) = (text[at].wrapping_sub(b'0'), text[at + 1].wrapping_sub(b'0'));
    if tens > 9 || units > 9 {
        return Err(ParseError::Invalid);
    }
    Ok(u32::from(tens) * 10 + u32::from(units))
}

/// The nanoseconds a fraction is and what follows its digits. Past the ninth, the digits are left out.
fn fraction(text: &[u8]) -> Result<(u32, &[u8]), ParseError> {
    let Some(first) = text.first() else {
        return Err(ParseError::TooShort);
    };
    if !first.is_ascii_digit() {
        return Err(ParseError::Invalid);
    }
    let count = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let kept = count.min(NANOSECOND_DIGITS);
    let written = text[..kept].iter().fold(0_u32, |sum, digit| sum * 10 + u32::from(digit - b'0'));
    Ok((written * 10_u32.pow((NANOSECOND_DIGITS - kept) as u32), &text[count..]))
}

/// The seconds east of UTC an offset is, which is the whole of what is left of the text: `Z`, or a sign, two
/// digits of hours, a colon and two digits of minutes.
fn offset(text: &[u8]) -> Result<i32, ParseError> {
    let (negative, rest) = match text {
        [] => return Err(ParseError::TooShort),
        [b'Z' | b'z', rest @ ..] => {
            return if rest.is_empty() { Ok(0) } else { Err(ParseError::TooLong) };
        }
        [b'+', rest @ ..] => (false, rest),
        [b'-', rest @ ..] => (true, rest),
        _ => match text.strip_prefix(&MINUS_SIGN) {
            Some(rest) => (true, rest),
            None => return Err(ParseError::Invalid),
        },
    };
    if rest.len() < 2 {
        return Err(ParseError::TooShort);
    }
    let hours = two_digits(rest, 0)?;
    match rest.get(2) {
        None => return Err(ParseError::TooShort),
        Some(b':') => {}
        Some(_) => return Err(ParseError::Invalid),
    }
    let rest = &rest[3..];
    if rest.len() < 2 {
        return Err(ParseError::TooShort);
    }
    let minutes = two_digits(rest, 0)?;
    if minutes > 59 {
        return Err(ParseError::OutOfRange);
    }
    if rest.len() > 2 {
        return Err(ParseError::TooLong);
    }
    let seconds = (hours * 3_600 + minutes * 60) as i32;
    Ok(if negative { -seconds } else { seconds })
}

impl DateTime<FixedOffset> {
    /// The instant a text of RFC 3339 is: a date, `T` or a space, a time with or without a fraction of a second,
    /// and `Z` or an offset of hours and minutes. Letters are read in either case, and a second 60 as a leap
    /// second.
    ///
    /// # Errors
    ///
    /// Says why when the text is not an instant written so.
    pub fn parse_from_rfc3339(text: &str) -> Result<Self, ParseError> {
        let bytes = text.as_bytes();
        if bytes.len() < TO_THE_SECOND {
            return Err(ParseError::TooShort);
        }
        let separator = |at: usize, wanted: u8| {
            if bytes[at] == wanted { Ok(()) } else { Err(ParseError::Invalid) }
        };
        let year = two_digits(bytes, 0)? * 100 + two_digits(bytes, 2)?;
        separator(4, b'-')?;
        let month = two_digits(bytes, 5)?;
        separator(7, b'-')?;
        let day = two_digits(bytes, 8)?;
        let date =
            NaiveDate::from_ymd_opt(year as i32, month, day).ok_or(ParseError::OutOfRange)?;
        if !matches!(bytes[10], b'T' | b't' | b' ') {
            return Err(ParseError::Invalid);
        }
        let hour = two_digits(bytes, 11)?;
        separator(13, b':')?;
        let minute = two_digits(bytes, 14)?;
        separator(16, b':')?;
        // A leap second is the last second of its minute with a second more of nanoseconds.
        let (second, leap) = match two_digits(bytes, 17)? {
            60 => (59, NANOSECONDS_OF_SECOND),
            second => (second, 0),
        };
        let (nanoseconds, rest) = match bytes.get(TO_THE_SECOND) {
            Some(b'.') => fraction(&bytes[TO_THE_SECOND + 1..])?,
            _ => (0, &bytes[TO_THE_SECOND..]),
        };
        let time = NaiveTime::from_hms_nano_opt(hour, minute, second, leap + nanoseconds)
            .ok_or(ParseError::OutOfRange)?;
        let zone = FixedOffset::east_opt(offset(rest)?).ok_or(ParseError::OutOfRange)?;
        date.and_time(time).and_local_timezone(zone).single().ok_or(ParseError::OutOfRange)
    }
}
