//! The fields of the text of a date or an interval, and what can be wrong in it.

use teseladb_rel_core::{SqlError, states};

use super::tokens::date_token;
use crate::support::bad_syntax;

/// How many bytes the longest text of a date has.
pub const MAX_DATE_LENGTH: usize = 128;
/// How many fields a date can have.
pub const MAX_FIELDS: usize = 25;

/// The bits of the parts that a text has.
pub mod field {
    /// A word that is a whole value.
    pub const RESERVED: u32 = 1;
    /// The month.
    pub const MONTH: u32 = 1 << 1;
    /// The year.
    pub const YEAR: u32 = 1 << 2;
    /// The day.
    pub const DAY: u32 = 1 << 3;
    /// The zone.
    pub const ZONE: u32 = 1 << 5;
    /// A zone in daylight saving time.
    pub const DST_ZONE: u32 = 1 << 6;
    /// An abbreviation that changes its meaning.
    pub const DYNAMIC_ZONE: u32 = 1 << 7;
    /// `am` or `pm`.
    pub const MERIDIAN: u32 = 1 << 9;
    /// The hour.
    pub const HOUR: u32 = 1 << 10;
    /// The minute.
    pub const MINUTE: u32 = 1 << 11;
    /// The second.
    pub const SECOND: u32 = 1 << 12;
    /// The milliseconds.
    pub const MILLISECOND: u32 = 1 << 13;
    /// The microseconds.
    pub const MICROSECOND: u32 = 1 << 14;
    /// The day of the year.
    pub const YEAR_DAY: u32 = 1 << 15;
    /// The day of the week.
    pub const WEEKDAY: u32 = 1 << 16;
    /// `ad` or `bc`.
    pub const ERA: u32 = 1 << 18;
    /// The weeks.
    pub const WEEK: u32 = 1 << 24;
    /// The decades.
    pub const DECADE: u32 = 1 << 25;
    /// The centuries.
    pub const CENTURY: u32 = 1 << 26;
    /// The millennia.
    pub const MILLENNIUM: u32 = 1 << 27;
    /// `dst` on its own.
    pub const DST_WORD: u32 = 1 << 28;
    /// The second and its fraction.
    pub const SECONDS: u32 = SECOND | MILLISECOND | MICROSECOND;
    /// A whole date.
    pub const DATE: u32 = YEAR | MONTH | DAY;
    /// A whole hour.
    pub const TIME: u32 = HOUR | MINUTE | SECONDS;
}

/// What is wrong in a text.
#[derive(Debug)]
pub enum Fault {
    /// It is not one of these values.
    Format,
    /// A part is out of its range.
    Field,
    /// A month or a day is out of its range, which can be because of the order of the parts.
    MonthOrDay,
    /// An interval is too long.
    Interval,
    /// A zone is too far from UTC.
    Displacement,
    /// There is no zone with this name.
    Zone(String),
    /// An abbreviation is of a zone that does not exist.
    Abbreviation(String, String),
    /// Something else failed.
    Other(SqlError),
}

/// What reading a text gives.
pub type Read<T> = Result<T, Fault>;

impl From<SqlError> for Fault {
    fn from(error: SqlError) -> Fault {
        Fault::Other(error)
    }
}

impl Fault {
    /// The error for the client, with the text and the name of the type.
    #[cold]
    pub fn error(self, text: &str, type_name: &str) -> SqlError {
        let of = |code, what: &str| SqlError::new(code, format!("{what} out of range: \"{text}\""));
        let no_zone =
            |code, name: &str| SqlError::new(code, format!("time zone \"{name}\" not recognized"));
        match self {
            Fault::Format => {
                let error = bad_syntax(type_name, text);
                SqlError { code: states::INVALID_DATETIME_FORMAT, ..error }
            }
            Fault::Field => of(states::DATETIME_FIELD_OVERFLOW, "date/time field value"),
            Fault::MonthOrDay => of(states::DATETIME_FIELD_OVERFLOW, "date/time field value")
                .hint("Perhaps you need a different \"DateStyle\" setting."),
            Fault::Interval => of(states::INTERVAL_FIELD_OVERFLOW, "interval field value"),
            Fault::Displacement => {
                of(states::INVALID_TIME_ZONE_DISPLACEMENT_VALUE, "time zone displacement")
            }
            Fault::Zone(name) => no_zone(states::INVALID_PARAMETER_VALUE, &name),
            Fault::Abbreviation(zone, word) => {
                no_zone(states::CONFIG_FILE_ERROR, &zone).detail(format!(
                    "This time zone name appears in the configuration file for time zone \
                     abbreviation \"{word}\"."
                ))
            }
            Fault::Other(error) => error,
        }
    }
}

/// The kind of a field, by how it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A number.
    Number,
    /// A word.
    Word,
    /// Numbers and words with a mark between them, or a zone.
    Date,
    /// Numbers with colons.
    Time,
    /// A number with a sign.
    Zone,
    /// A word with a sign.
    Special,
}

/// A field: its kind and its text, with its letters in lower case.
pub type Field = (FieldKind, String);

/// Copies characters to a field while they fit in the space of all the fields.
struct Splitter<'a> {
    text: &'a [u8],
    at: usize,
    out: String,
    room: usize,
}

impl Splitter<'_> {
    /// The next byte, or 0 at the end.
    fn next(&self) -> u8 {
        self.text.get(self.at).copied().unwrap_or(0)
    }

    fn copy(&mut self) -> Read<()> {
        if self.room <= 1 {
            return Err(Fault::Format);
        }
        self.out.push(self.next().to_ascii_lowercase() as char);
        (self.at, self.room) = (self.at + 1, self.room - 1);
        Ok(())
    }

    fn copy_while(&mut self, accept: impl Fn(u8) -> bool) -> Read<()> {
        while accept(self.next()) {
            self.copy()?;
        }
        Ok(())
    }

    /// A field that starts with a digit.
    fn number(&mut self) -> Read<FieldKind> {
        self.copy_while(|b| b.is_ascii_digit())?;
        let mark = self.next();
        if mark == b':' {
            self.copy_while(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))?;
            return Ok(FieldKind::Time);
        }
        if !matches!(mark, b'-' | b'/' | b'.') {
            return Ok(FieldKind::Number);
        }
        self.copy()?;
        if !self.next().is_ascii_digit() {
            self.copy_while(|b| b.is_ascii_alphanumeric() || b == mark)?;
            return Ok(FieldKind::Date);
        }
        self.copy_while(|b| b.is_ascii_digit())?;
        if self.next() == mark {
            self.copy_while(|b| b.is_ascii_digit() || b == mark)?;
            return Ok(FieldKind::Date);
        }
        Ok(if mark == b'.' { FieldKind::Number } else { FieldKind::Date })
    }

    /// A field that starts with a letter.
    fn word(&mut self) -> Read<FieldKind> {
        self.copy_while(|b| b.is_ascii_alphabetic())?;
        let is_date = match self.next() {
            b'-' | b'/' | b'.' => true,
            // The offset of a zone like `EST5EDT`, unless it is a word that goes on its own.
            b'+' | b'0'..=b'9' => date_token(&self.out).is_none(),
            _ => false,
        };
        if !is_date {
            return Ok(FieldKind::Word);
        }
        self.copy()?;
        self.copy_while(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'/' | b'_' | b'.' | b':')
        })?;
        Ok(FieldKind::Date)
    }

    /// A field that starts with a sign.
    fn signed(&mut self) -> Read<FieldKind> {
        self.copy()?;
        while is_blank(self.next()) {
            self.at += 1;
        }
        if self.next().is_ascii_digit() {
            self.copy_while(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b'-'))?;
            return Ok(FieldKind::Zone);
        }
        if self.next().is_ascii_alphabetic() {
            self.copy_while(|b| b.is_ascii_alphabetic())?;
            return Ok(FieldKind::Special);
        }
        Err(Fault::Format)
    }
}

fn is_blank(byte: u8) -> bool {
    crate::numutils::is_space(byte)
}

/// The fields of a text, which have to fit in some bytes with one more for each.
pub fn split(text: &str, room: usize) -> Read<Vec<Field>> {
    let mut from = Splitter { text: text.as_bytes(), at: 0, out: String::new(), room };
    let mut fields = vec![];
    while from.at < from.text.len() {
        let first = from.next();
        if is_blank(first) {
            from.at += 1;
            continue;
        }
        if fields.len() >= MAX_FIELDS {
            return Err(Fault::Format);
        }
        let kind = match first {
            b'0'..=b'9' => from.number()?,
            b'.' => {
                from.copy()?;
                from.copy_while(|b| b.is_ascii_digit())?;
                FieldKind::Number
            }
            b'+' | b'-' => from.signed()?,
            _ if first.is_ascii_alphabetic() => from.word()?,
            _ if first.is_ascii_punctuation() => {
                from.at += 1;
                continue;
            }
            _ => return Err(Fault::Format),
        };
        from.room = from.room.saturating_sub(1);
        fields.push((kind, std::mem::take(&mut from.out)));
    }
    Ok(fields)
}

/// The whole number at the start of a text, or `None` if it does not fit, and what follows it. It is 0 without digits.
pub fn whole_number(text: &str) -> (Option<i64>, &str) {
    let number = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let sign = usize::from(number.starts_with(['-', '+']));
    let digits = number.as_bytes()[sign..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return (Some(0), text);
    }
    let (number, rest) = number.split_at(sign + digits);
    (number.parse().ok(), rest)
}

/// The same for a number of four bytes, whose failure is a fault.
pub fn small_number(text: &str, fault: Fault) -> Read<(i32, &str)> {
    let (value, rest) = whole_number(text);
    match value.and_then(|v| i32::try_from(v).ok()) {
        Some(value) => Ok((value, rest)),
        None => Err(fault),
    }
}

/// The decimals after a point that starts the text.
pub fn fraction(text: &str) -> Read<f64> {
    if text == "." {
        return Ok(0.0);
    }
    if !text.bytes().skip(1).all(|b| b.is_ascii_digit()) {
        return Err(Fault::Format);
    }
    text.parse().map_err(|_| Fault::Format)
}

/// The microseconds of the decimals of a second.
pub fn fraction_of_second(text: &str) -> Read<i32> {
    Ok((fraction(text)? * 1_000_000.0).round_ties_even() as i32)
}
