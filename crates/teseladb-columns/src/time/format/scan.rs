//! The small readers a pattern is read with. Each takes the text from where it is and gives what it read and
//! the text after it.

use super::ParseError;
use crate::time::Weekday;

type Scanned<'a, T> = Result<(T, &'a str), ParseError>;

/// The digits of a fraction of a second that a nanosecond tells apart.
const NANOSECOND_DIGITS: usize = 9;
const SECONDS_OF_HOUR: i32 = 3_600;
const SECONDS_OF_MINUTE: i32 = 60;

/// The months by their first three letters, in lower case, and the letters their names go on with.
const MONTHS: [(&[u8; 3], &[u8]); 12] = [
    (b"jan", b"uary"),
    (b"feb", b"ruary"),
    (b"mar", b"ch"),
    (b"apr", b"il"),
    (b"may", b""),
    (b"jun", b"e"),
    (b"jul", b"y"),
    (b"aug", b"ust"),
    (b"sep", b"tember"),
    (b"oct", b"ober"),
    (b"nov", b"ember"),
    (b"dec", b"ember"),
];

/// The days of the week the same way, from Monday.
const WEEKDAYS: [(&[u8; 3], &[u8], Weekday); 7] = [
    (b"mon", b"day", Weekday::Mon),
    (b"tue", b"sday", Weekday::Tue),
    (b"wed", b"nesday", Weekday::Wed),
    (b"thu", b"rsday", Weekday::Thu),
    (b"fri", b"day", Weekday::Fri),
    (b"sat", b"urday", Weekday::Sat),
    (b"sun", b"day", Weekday::Sun),
];

/// A number of `least` to `most` digits. It ends at the first byte that is not a digit.
pub(super) fn number(text: &str, least: usize, most: usize) -> Scanned<'_, i64> {
    let bytes = text.as_bytes();
    if bytes.len() < least {
        return Err(ParseError::TooShort);
    }
    let count = bytes.iter().take(most).take_while(|byte| byte.is_ascii_digit()).count();
    if count < least {
        return Err(ParseError::Invalid);
    }
    let mut value = 0_i64;
    for digit in &bytes[..count] {
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(i64::from(digit - b'0')))
            .ok_or(ParseError::OutOfRange)?;
    }
    // The digits are of one byte each, so the text can be cut after them.
    Ok((value, &text[count..]))
}

/// The nanoseconds a fraction of any count of digits is. Past the ninth, the digits are read and left out.
pub(super) fn nanosecond(text: &str) -> Scanned<'_, i64> {
    let (value, rest) = number(text, 1, NANOSECOND_DIGITS)?;
    let digits = text.len() - rest.len();
    let scaled = value * 10_i64.pow((NANOSECOND_DIGITS - digits) as u32);
    Ok((scaled, rest.trim_start_matches(|letter: char| letter.is_ascii_digit())))
}

/// The nanoseconds a fraction of exactly so many digits is.
pub(super) fn nanosecond_fixed(text: &str, digits: usize) -> Scanned<'_, i64> {
    let (value, rest) = number(text, digits, digits)?;
    Ok((value * 10_i64.pow((NANOSECOND_DIGITS - digits) as u32), rest))
}

/// The first three bytes of a text in lower case, when it has them.
fn three_letters(text: &str) -> Result<[u8; 3], ParseError> {
    match text.as_bytes() {
        // The sixth bit set makes an ASCII capital its small letter; a name is found only among letters.
        [a, b, c, ..] => Ok([a | 32, b | 32, c | 32]),
        _ => Err(ParseError::TooShort),
    }
}

/// What follows a name of three letters, without the rest of the name when the text goes on with it.
fn after_name<'a>(text: &'a str, rest_of_name: &[u8]) -> &'a str {
    let after = &text.as_bytes()[3..];
    let whole = after.len() >= rest_of_name.len()
        && after[..rest_of_name.len()].eq_ignore_ascii_case(rest_of_name);
    // The three letters and the rest of the name are ASCII, so the text can be cut after them.
    &text[3 + if whole { rest_of_name.len() } else { 0 }..]
}

/// A month by its first three letters, from 0. With `long`, the rest of its name is read too when it is there.
pub(super) fn month0(text: &str, long: bool) -> Scanned<'_, u8> {
    let letters = three_letters(text)?;
    let month = MONTHS.iter().position(|(name, _)| **name == letters).ok_or(ParseError::Invalid)?;
    Ok((month as u8, after_name(text, if long { MONTHS[month].1 } else { b"" })))
}

/// A day of the week by its first three letters, and with `long` by its name when the text has it.
pub(super) fn weekday(text: &str, long: bool) -> Scanned<'_, Weekday> {
    let letters = three_letters(text)?;
    let (_, rest_of_name, day) =
        WEEKDAYS.iter().find(|(name, _, _)| **name == letters).ok_or(ParseError::Invalid)?;
    Ok((*day, after_name(text, if long { rest_of_name } else { b"" })))
}

/// What may stand between the hours and the minutes of an offset.
fn colons_and_spaces(text: &str) -> &str {
    text.trim_start_matches(|letter: char| letter == ':' || letter.is_whitespace())
}

/// Two bytes of a text, when it has them.
fn two_bytes(text: &str) -> Option<(u8, u8)> {
    match text.as_bytes() {
        [a, b, ..] => Some((*a, *b)),
        _ => None,
    }
}

/// The seconds east of UTC an offset is: a sign, which may be the minus of the typographers, two digits of
/// hours, colons or spaces, and two digits of minutes. With `zulu`, a `Z` is UTC. With `hours_alone`, the
/// minutes may be missing at the end of the text.
pub(super) fn offset(text: &str, zulu: bool, hours_alone: bool) -> Scanned<'_, i32> {
    if zulu && let Some(b'Z' | b'z') = text.as_bytes().first() {
        return Ok((0, &text[1..]));
    }
    let mut letters = text.chars();
    let negative = match letters.next() {
        Some('+') => false,
        Some('-' | '\u{2212}') => true,
        Some(_) => return Err(ParseError::Invalid),
        None => return Err(ParseError::TooShort),
    };
    let rest = letters.as_str();
    let hours = match two_bytes(rest).ok_or(ParseError::TooShort)? {
        (tens @ b'0'..=b'9', units @ b'0'..=b'9') => i32::from((tens - b'0') * 10 + (units - b'0')),
        _ => return Err(ParseError::Invalid),
    };
    let rest = colons_and_spaces(&rest[2..]);
    let (minutes, rest) = match two_bytes(rest) {
        Some((tens @ b'0'..=b'5', units @ b'0'..=b'9')) => {
            (i32::from((tens - b'0') * 10 + (units - b'0')), &rest[2..])
        }
        Some((b'6'..=b'9', b'0'..=b'9')) => return Err(ParseError::OutOfRange),
        Some(_) => return Err(ParseError::Invalid),
        None if hours_alone && rest.is_empty() => (0, rest),
        None => return Err(ParseError::TooShort),
    };
    let seconds = hours * SECONDS_OF_HOUR + minutes * SECONDS_OF_MINUTE;
    Ok((if negative { -seconds } else { seconds }, rest))
}
