//! A date, a time or an instant written by the items of a pattern.

use std::borrow::Borrow;
use std::fmt::{self, Write};

use super::parsed::weeks_from;
use super::{Fixed, Item, Numeric, Pad, StrftimeItems};
use crate::time::date::Day;
use crate::time::{
    DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone,
    Timelike, Weekday,
};

const NANOSECONDS_OF_SECOND: u32 = 1_000_000_000;
const NANOSECONDS_OF_MILLISECOND: u32 = 1_000_000;
const NANOSECONDS_OF_MICROSECOND: u32 = 1_000;
const SECONDS_OF_DAY: i64 = 86_400;
const SHORT_MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const LONG_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
/// The days of the week from Sunday.
const SHORT_WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const LONG_WEEKDAYS: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// How many digits the fraction of a second is written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecondsFormat {
    /// None: the whole seconds.
    Secs,
    /// Three.
    Millis,
    /// Six.
    Micros,
    /// Nine.
    Nanos,
    /// None, three, six or nine: the fewest that lose nothing.
    AutoSi,
}

/// How much of an offset is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OffsetParts {
    Hours,
    /// To the nearest minute.
    Minutes,
    Seconds,
}

/// A value and the items it will be written by, when it is displayed. A value that lacks a part the items ask
/// for, as a date asked for its hour, fails to be written.
#[derive(Debug, Clone)]
pub struct DelayedFormat<I> {
    date: Option<Day>,
    time: Option<NaiveTime>,
    /// The zone as it names itself, and its offset.
    offset: Option<(String, FixedOffset)>,
    items: I,
}

/// Two digits of a number under 100, with what fills the place of a tens that is zero. A number past 99, which
/// only the hundreds of a year past 9999 are, is written with the character its tens fall on after the digits.
fn write_two(w: &mut impl Write, value: u8, pad: Pad) -> fmt::Result {
    match (value / 10, pad) {
        (0, Pad::None) => {}
        (0, Pad::Space) => w.write_char(' ')?,
        (tens, _) => w.write_char(char::from(b'0' + tens))?,
    }
    w.write_char(char::from(b'0' + value % 10))
}

/// A number filled up to a width, with its sign always when asked.
fn write_wide(w: &mut impl Write, width: usize, value: i64, pad: Pad, signed: bool) -> fmt::Result {
    match (signed, pad) {
        (true, Pad::None) => write!(w, "{value:+}"),
        (true, Pad::Zero) => write!(w, "{value:+0width$}", width = width + 1),
        (true, Pad::Space) => write!(w, "{value:+width$}", width = width + 1),
        (false, Pad::None) => write!(w, "{value}"),
        (false, Pad::Zero) => write!(w, "{value:0width$}"),
        (false, Pad::Space) => write!(w, "{value:width$}"),
    }
}

/// A year: four digits, and a sign before the year 0 and after 9999.
fn write_year(w: &mut impl Write, year: i32, pad: Pad) -> fmt::Result {
    if (1000..=9999).contains(&year) {
        write!(w, "{year}")
    } else {
        write_wide(w, 4, i64::from(year), pad, !(0..10_000).contains(&year))
    }
}

/// An offset: its sign and its hours, and its minutes and seconds as asked. With `zulu`, UTC is a `Z`.
fn write_offset(
    w: &mut impl Write,
    offset: FixedOffset,
    parts: OffsetParts,
    colon: bool,
    zulu: bool,
) -> fmt::Result {
    let seconds = offset.local_minus_utc();
    if zulu && seconds == 0 {
        return w.write_char('Z');
    }
    let (sign, seconds) = if seconds < 0 { ('-', -seconds) } else { ('+', seconds) };
    let minutes = if parts == OffsetParts::Minutes { (seconds + 30) / 60 } else { seconds / 60 };
    write!(w, "{sign}{:02}", minutes / 60)?;
    let colon = if colon { ":" } else { "" };
    if parts != OffsetParts::Hours {
        write!(w, "{colon}{:02}", minutes % 60)?;
    }
    if parts == OffsetParts::Seconds {
        write!(w, "{colon}{:02}", seconds % 60)?;
    }
    Ok(())
}

/// The fraction of a second with the fewest digits of three, six or nine that lose nothing, after a point.
fn write_fraction(w: &mut impl Write, nanos: u32) -> fmt::Result {
    if nanos == 0 {
        Ok(())
    } else if nanos.is_multiple_of(NANOSECONDS_OF_MILLISECOND) {
        write!(w, ".{:03}", nanos / NANOSECONDS_OF_MILLISECOND)
    } else if nanos.is_multiple_of(NANOSECONDS_OF_MICROSECOND) {
        write!(w, ".{:06}", nanos / NANOSECONDS_OF_MICROSECOND)
    } else {
        write!(w, ".{nanos:09}")
    }
}

/// A local date and time and its offset as RFC 3339 writes them.
fn write_internet(
    w: &mut impl Write,
    date: Day,
    time: NaiveTime,
    offset: FixedOffset,
    fraction: SecondsFormat,
    zulu: bool,
) -> fmt::Result {
    let year = date.year();
    if (0..=9999).contains(&year) {
        write!(w, "{year:04}")?;
    } else {
        write!(w, "{year:+05}")?;
    }
    // A leap second is the second 60.
    let (second, nanos) = match time.nanosecond().checked_sub(NANOSECONDS_OF_SECOND) {
        Some(nanos) => (time.second() + 1, nanos),
        None => (time.second(), time.nanosecond()),
    };
    write!(
        w,
        "-{:02}-{:02}T{:02}:{:02}:{second:02}",
        date.month(),
        date.day(),
        time.hour(),
        time.minute()
    )?;
    match fraction {
        SecondsFormat::Secs => {}
        SecondsFormat::Millis => write!(w, ".{:03}", nanos / NANOSECONDS_OF_MILLISECOND)?,
        SecondsFormat::Micros => write!(w, ".{:06}", nanos / NANOSECONDS_OF_MICROSECOND)?,
        SecondsFormat::Nanos => write!(w, ".{nanos:09}")?,
        SecondsFormat::AutoSi => write_fraction(w, nanos)?,
    }
    write_offset(w, offset, OffsetParts::Minutes, true, zulu)
}

impl<'a, I: Iterator<Item = B> + Clone, B: Borrow<Item<'a>>> DelayedFormat<I> {
    /// Writes the value by its items.
    ///
    /// # Errors
    ///
    /// When the value lacks a part an item asks for, the pattern has a specifier there is not, or the writer
    /// fails.
    pub fn write_to(&self, w: &mut impl Write) -> fmt::Result {
        for item in self.items.clone() {
            match *item.borrow() {
                Item::Literal(text) | Item::Space(text) => w.write_str(text)?,
                Item::Numeric(part, pad) => self.write_numeric(w, part, pad)?,
                Item::Fixed(part) => self.write_fixed(w, part)?,
                Item::Error => return Err(fmt::Error),
            }
        }
        Ok(())
    }

    fn write_numeric(&self, w: &mut impl Write, part: Numeric, pad: Pad) -> fmt::Result {
        // The hundreds of a year are cut to a byte, as the two digits they are written with ask.
        match (part, self.date, self.time) {
            (Numeric::Year, Some(date), _) => write_year(w, date.year(), pad),
            (Numeric::YearDiv100, Some(date), _) => {
                write_two(w, date.year().div_euclid(100) as u8, pad)
            }
            (Numeric::YearMod100, Some(date), _) => {
                write_two(w, date.year().rem_euclid(100) as u8, pad)
            }
            (Numeric::IsoYear, Some(date), _) => write_year(w, date.iso_week().year(), pad),
            (Numeric::IsoYearMod100, Some(date), _) => {
                write_two(w, date.iso_week().year().rem_euclid(100) as u8, pad)
            }
            (Numeric::Quarter, Some(date), _) => write!(w, "{}", date.quarter()),
            (Numeric::Month, Some(date), _) => write_two(w, date.month() as u8, pad),
            (Numeric::Day, Some(date), _) => write_two(w, date.day() as u8, pad),
            (Numeric::WeekFromSun, Some(date), _) => {
                write_two(w, weeks_from(&date, Weekday::Sun) as u8, pad)
            }
            (Numeric::WeekFromMon, Some(date), _) => {
                write_two(w, weeks_from(&date, Weekday::Mon) as u8, pad)
            }
            (Numeric::IsoWeek, Some(date), _) => write_two(w, date.iso_week().week() as u8, pad),
            (Numeric::NumDaysFromSun, Some(date), _) => {
                write!(w, "{}", date.weekday().num_days_from_sunday())
            }
            (Numeric::WeekdayFromMon, Some(date), _) => {
                write!(w, "{}", date.weekday().num_days_from_monday() + 1)
            }
            (Numeric::Ordinal, Some(date), _) => {
                write_wide(w, 3, i64::from(date.ordinal()), pad, false)
            }
            (Numeric::Hour, _, Some(time)) => write_two(w, time.hour() as u8, pad),
            (Numeric::Hour12, _, Some(time)) => write_two(w, time.hour12().1 as u8, pad),
            (Numeric::Minute, _, Some(time)) => write_two(w, time.minute() as u8, pad),
            (Numeric::Second, _, Some(time)) => {
                write_two(w, (time.second() + time.nanosecond() / NANOSECONDS_OF_SECOND) as u8, pad)
            }
            (Numeric::Nanosecond, _, Some(time)) => {
                write_wide(w, 9, i64::from(time.nanosecond() % NANOSECONDS_OF_SECOND), pad, false)
            }
            (Numeric::Timestamp, Some(date), Some(time)) => {
                let offset = self
                    .offset
                    .as_ref()
                    .map_or(0, |(_, offset)| i64::from(offset.local_minus_utc()));
                let local = date.0 * SECONDS_OF_DAY + i64::from(time.num_seconds_from_midnight());
                write_wide(w, 9, local - offset, pad, false)
            }
            _ => Err(fmt::Error),
        }
    }

    fn write_fixed(&self, w: &mut impl Write, part: Fixed) -> fmt::Result {
        let offset = self.offset.as_ref();
        match (part, self.date, self.time, offset) {
            (Fixed::ShortMonthName, Some(date), _, _) => {
                w.write_str(SHORT_MONTHS[date.month() as usize - 1])
            }
            (Fixed::LongMonthName, Some(date), _, _) => {
                w.write_str(LONG_MONTHS[date.month() as usize - 1])
            }
            (Fixed::ShortWeekdayName, Some(date), _, _) => {
                w.write_str(SHORT_WEEKDAYS[date.weekday().num_days_from_sunday() as usize])
            }
            (Fixed::LongWeekdayName, Some(date), _, _) => {
                w.write_str(LONG_WEEKDAYS[date.weekday().num_days_from_sunday() as usize])
            }
            (Fixed::LowerAmPm, _, Some(time), _) => {
                w.write_str(if time.hour12().0 { "pm" } else { "am" })
            }
            (Fixed::UpperAmPm, _, Some(time), _) => {
                w.write_str(if time.hour12().0 { "PM" } else { "AM" })
            }
            (Fixed::Nanosecond, _, Some(time), _) => {
                write_fraction(w, time.nanosecond() % NANOSECONDS_OF_SECOND)
            }
            (Fixed::Nanosecond3, _, Some(time), _) => {
                write!(w, ".{:03}", time.nanosecond() / NANOSECONDS_OF_MILLISECOND % 1_000)
            }
            (Fixed::Nanosecond6, _, Some(time), _) => {
                write!(w, ".{:06}", time.nanosecond() / NANOSECONDS_OF_MICROSECOND % 1_000_000)
            }
            (Fixed::Nanosecond9, _, Some(time), _) => {
                write!(w, ".{:09}", time.nanosecond() % NANOSECONDS_OF_SECOND)
            }
            (Fixed::Nanosecond3NoDot, _, Some(time), _) => {
                write!(w, "{:03}", time.nanosecond() / NANOSECONDS_OF_MILLISECOND % 1_000)
            }
            (Fixed::Nanosecond6NoDot, _, Some(time), _) => {
                write!(w, "{:06}", time.nanosecond() / NANOSECONDS_OF_MICROSECOND % 1_000_000)
            }
            (Fixed::Nanosecond9NoDot, _, Some(time), _) => {
                write!(w, "{:09}", time.nanosecond() % NANOSECONDS_OF_SECOND)
            }
            (Fixed::TimezoneName, _, _, Some((name, _))) => w.write_str(name),
            (Fixed::TimezoneOffset | Fixed::TimezoneOffsetZ, _, _, Some((_, offset))) => {
                write_offset(
                    w,
                    *offset,
                    OffsetParts::Minutes,
                    false,
                    part == Fixed::TimezoneOffsetZ,
                )
            }
            (Fixed::TimezoneOffsetColon | Fixed::TimezoneOffsetColonZ, _, _, Some((_, offset))) => {
                write_offset(
                    w,
                    *offset,
                    OffsetParts::Minutes,
                    true,
                    part == Fixed::TimezoneOffsetColonZ,
                )
            }
            (Fixed::TimezoneOffsetDoubleColon, _, _, Some((_, offset))) => {
                write_offset(w, *offset, OffsetParts::Seconds, true, false)
            }
            (Fixed::TimezoneOffsetTripleColon, _, _, Some((_, offset))) => {
                write_offset(w, *offset, OffsetParts::Hours, false, false)
            }
            (Fixed::RFC3339, Some(date), Some(time), Some((_, offset))) => {
                write_internet(w, date, time, *offset, SecondsFormat::AutoSi, false)
            }
            _ => Err(fmt::Error),
        }
    }
}

impl<'a, I: Iterator<Item = B> + Clone, B: Borrow<Item<'a>>> fmt::Display for DelayedFormat<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The whole text first, so that a width asked of the formatter is that of the whole.
        let mut text = String::new();
        self.write_to(&mut text)?;
        f.pad(&text)
    }
}

fn day_of(date: NaiveDate) -> Day {
    Day(i64::from(date.to_epoch_days()))
}

impl NaiveDate {
    /// The date, to be written by the items of a pattern.
    #[must_use]
    pub fn format_with_items<'a, I, B>(&self, items: I) -> DelayedFormat<I>
    where
        I: Iterator<Item = B> + Clone,
        B: Borrow<Item<'a>>,
    {
        DelayedFormat { date: Some(day_of(*self)), time: None, offset: None, items }
    }

    /// The date, to be written by a pattern.
    #[must_use]
    pub fn format<'a>(&self, pattern: &'a str) -> DelayedFormat<StrftimeItems<'a>> {
        self.format_with_items(StrftimeItems::new(pattern))
    }
}

impl NaiveTime {
    /// The time of day, to be written by the items of a pattern.
    #[must_use]
    pub fn format_with_items<'a, I, B>(&self, items: I) -> DelayedFormat<I>
    where
        I: Iterator<Item = B> + Clone,
        B: Borrow<Item<'a>>,
    {
        DelayedFormat { date: None, time: Some(*self), offset: None, items }
    }

    /// The time of day, to be written by a pattern.
    #[must_use]
    pub fn format<'a>(&self, pattern: &'a str) -> DelayedFormat<StrftimeItems<'a>> {
        self.format_with_items(StrftimeItems::new(pattern))
    }
}

impl NaiveDateTime {
    /// The date and time, to be written by the items of a pattern.
    #[must_use]
    pub fn format_with_items<'a, I, B>(&self, items: I) -> DelayedFormat<I>
    where
        I: Iterator<Item = B> + Clone,
        B: Borrow<Item<'a>>,
    {
        DelayedFormat {
            date: Some(day_of(self.date())),
            time: Some(self.time()),
            offset: None,
            items,
        }
    }

    /// The date and time, to be written by a pattern.
    #[must_use]
    pub fn format<'a>(&self, pattern: &'a str) -> DelayedFormat<StrftimeItems<'a>> {
        self.format_with_items(StrftimeItems::new(pattern))
    }
}

impl<Tz: TimeZone> DateTime<Tz> {
    /// The instant as RFC 3339 writes it, with the digits of fraction asked for and, with `zulu`, a `Z` for
    /// UTC in place of `+00:00`.
    #[must_use]
    pub fn to_rfc3339_opts(&self, fraction: SecondsFormat, zulu: bool) -> String {
        let (date, time) = self.local();
        let mut text = String::with_capacity(38);
        write_internet(&mut text, date, time, self.offset().fix(), fraction, zulu)
            .expect("a text takes all that is written to it");
        text
    }
}

impl<Tz: TimeZone> DateTime<Tz>
where
    Tz::Offset: fmt::Display,
{
    /// The instant in its zone, to be written by the items of a pattern.
    #[must_use]
    pub fn format_with_items<'a, I, B>(&self, items: I) -> DelayedFormat<I>
    where
        I: Iterator<Item = B> + Clone,
        B: Borrow<Item<'a>>,
    {
        let (date, time) = self.local();
        let offset = Some((self.offset().to_string(), self.offset().fix()));
        DelayedFormat { date: Some(date), time: Some(time), offset, items }
    }

    /// The instant in its zone, to be written by a pattern.
    #[must_use]
    pub fn format<'a>(&self, pattern: &'a str) -> DelayedFormat<StrftimeItems<'a>> {
        self.format_with_items(StrftimeItems::new(pattern))
    }
}
