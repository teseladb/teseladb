//! Dates and times as text by a pattern of `%` specifiers: the pattern cut into its items, a value written by
//! them, and a text read by them into the fields that fix a date, a time or an instant.

use std::fmt;

mod items;
mod parsed;
mod read;
mod scan;
mod write;

pub use items::StrftimeItems;
pub use parsed::Parsed;
pub use read::parse;
pub use write::{DelayedFormat, SecondsFormat};

/// What fills a number up to the width of its specifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pad {
    /// Nothing.
    None,
    /// Zeros.
    Zero,
    /// Spaces.
    Space,
}

/// A part of a date or a time that is written as a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Numeric {
    /// The year (`%Y`), with a sign when it is before the year 0 or after 9999.
    Year,
    /// The year divided by 100 (`%C`).
    YearDiv100,
    /// The year modulo 100 (`%y`).
    YearMod100,
    /// The year of the ISO week (`%G`).
    IsoYear,
    /// The year of the ISO week modulo 100 (`%g`).
    IsoYearMod100,
    /// The quarter, from 1 (`%q`).
    Quarter,
    /// The month, from 1 (`%m`).
    Month,
    /// The day of the month (`%d`).
    Day,
    /// The week of the year, counted from the first Sunday (`%U`).
    WeekFromSun,
    /// The week of the year, counted from the first Monday (`%W`).
    WeekFromMon,
    /// The ISO week (`%V`).
    IsoWeek,
    /// The day of the week, with Sunday as 0 (`%w`).
    NumDaysFromSun,
    /// The day of the week, with Monday as 1 (`%u`).
    WeekdayFromMon,
    /// The day of the year (`%j`).
    Ordinal,
    /// The hour of the day (`%H`).
    Hour,
    /// The hour of a clock of twelve hours (`%I`).
    Hour12,
    /// The minute (`%M`).
    Minute,
    /// The second, 60 in a leap second (`%S`).
    Second,
    /// The nanoseconds past the second (`%f`).
    Nanosecond,
    /// The seconds from the first instant of 1970 in UTC (`%s`).
    Timestamp,
}

/// A part of a date or a time that has its own way of being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fixed {
    /// The first three letters of the month (`%b`).
    ShortMonthName,
    /// The name of the month (`%B`).
    LongMonthName,
    /// The first three letters of the day of the week (`%a`).
    ShortWeekdayName,
    /// The name of the day of the week (`%A`).
    LongWeekdayName,
    /// `am` or `pm` (`%P`).
    LowerAmPm,
    /// `AM` or `PM` (`%p`).
    UpperAmPm,
    /// A point and the fraction of the second with the three, six or nine digits it needs (`%.f`).
    Nanosecond,
    /// A point and three digits of the fraction (`%.3f`).
    Nanosecond3,
    /// A point and six digits of the fraction (`%.6f`).
    Nanosecond6,
    /// A point and nine digits of the fraction (`%.9f`).
    Nanosecond9,
    /// Three digits of the fraction (`%3f`).
    Nanosecond3NoDot,
    /// Six digits of the fraction (`%6f`).
    Nanosecond6NoDot,
    /// Nine digits of the fraction (`%9f`).
    Nanosecond9NoDot,
    /// The zone as it names itself (`%Z`). When read, the word is left out.
    TimezoneName,
    /// The offset with a colon: `+09:30` (`%:z`).
    TimezoneOffsetColon,
    /// The offset with its seconds: `+09:30:00` (`%::z`).
    TimezoneOffsetDoubleColon,
    /// The hours of the offset: `+09` (`%:::z`).
    TimezoneOffsetTripleColon,
    /// The offset with a colon, or `Z` for UTC. No specifier gives it.
    TimezoneOffsetColonZ,
    /// The offset: `+0930` (`%z`).
    TimezoneOffset,
    /// The offset, or `Z` for UTC. No specifier gives it.
    TimezoneOffsetZ,
    /// The offset, read with its minutes or without them, or `Z` (`%#z`).
    TimezoneOffsetPermissive,
    /// The date and time of RFC 2822. No specifier gives it, and it is neither written nor read.
    RFC2822,
    /// The date and time of RFC 3339 (`%+`).
    RFC3339,
}

/// A piece of a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Item<'a> {
    /// A text that is written and read as it is.
    Literal(&'a str),
    /// White space: written as it is, and read as any white space or none.
    Space(&'a str),
    /// A number with its padding.
    Numeric(Numeric, Pad),
    /// A part with its own way of being written.
    Fixed(Fixed),
    /// A specifier there is not.
    Error,
}

/// Why a text is not a date, a time or an instant, or a pattern is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParseError {
    /// A field has a value its calendar, its clock or its zone does not have.
    OutOfRange,
    /// Two fields say different things.
    Impossible,
    /// The fields do not fix one date or one time.
    NotEnough,
    /// A character is not one its place takes.
    Invalid,
    /// The text ends before the pattern does.
    TooShort,
    /// The text goes on after the pattern.
    TooLong,
    /// The pattern has a specifier there is not.
    BadFormat,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "input is out of range",
            Self::Impossible => "no possible date and time matching input",
            Self::NotEnough => "input is not enough for unique date and time",
            Self::Invalid => "input contains invalid characters",
            Self::TooShort => "premature end of input",
            Self::TooLong => "trailing input",
            Self::BadFormat => "bad or unsupported format string",
        })
    }
}

impl std::error::Error for ParseError {}
