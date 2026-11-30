//! A date of the calendar, without a time or a zone.

use std::fmt;

use teseladb_tz::civil::{civil_from_days, days_from_civil, month_len};

use super::{Days, Months, NaiveDateTime, NaiveTime, TimeDelta};

/// The day numbers, counted from 1970-01-01, of the first and the last date: the first of January of the year
/// -262143 and the last of December of the year 262142.
const FIRST_DAY: i32 = -96_465_292;
const LAST_DAY: i32 = 95_026_236;
/// The years of those two dates.
const FIRST_YEAR: i32 = -262_143;
const LAST_YEAR: i32 = 262_142;
/// What the count of days from the first day of the year 1, which is its day 1, adds to the count from 1970.
const DAYS_FROM_CE_TO_EPOCH: i32 = 719_163;
/// The months of a year.
const MONTHS_OF_YEAR: i64 = 12;

/// A date of the Gregorian calendar, kept as its day number from 1970-01-01.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveDate {
    days: i32,
}

impl Default for NaiveDate {
    /// The first of January of 1970.
    fn default() -> Self {
        Self { days: 0 }
    }
}

impl NaiveDate {
    /// The first date there is.
    pub const MIN: Self = Self { days: FIRST_DAY };
    /// The last date there is.
    pub const MAX: Self = Self { days: LAST_DAY };
    /// The first of January of 1970, the date the days are counted from.
    pub(crate) const EPOCH: Self = Self { days: 0 };

    /// The date of a year, a month from 1 and a day from 1, when the calendar has it and it is within the bounds.
    #[must_use]
    pub const fn from_ymd_opt(year: i32, month: u32, day: u32) -> Option<Self> {
        // A constant function has no conversion to a wider number but the cast, which loses nothing here.
        let (wide_year, wide_month, wide_day) = (year as i64, month as i64, day as i64);
        if year < FIRST_YEAR
            || year > LAST_YEAR
            || wide_month < 1
            || wide_month > MONTHS_OF_YEAR
            || wide_day < 1
            || wide_day > month_len(wide_year, wide_month)
        {
            return None;
        }
        // A date of a year within the bounds has a day number of 32 bits.
        Some(Self { days: days_from_civil(wide_year, wide_month, wide_day) as i32 })
    }

    /// The date so many days from 1970-01-01, when it is within the bounds.
    #[must_use]
    pub const fn from_epoch_days(days: i32) -> Option<Self> {
        if days < FIRST_DAY || days > LAST_DAY { None } else { Some(Self { days }) }
    }

    /// The date so many days from the last day of the year 0: the first of January of the year 1 is day 1.
    #[must_use]
    pub const fn from_num_days_from_ce_opt(days: i32) -> Option<Self> {
        match days.checked_sub(DAYS_FROM_CE_TO_EPOCH) {
            Some(days) => Self::from_epoch_days(days),
            None => None,
        }
    }

    /// The days from 1970-01-01 to this date.
    #[must_use]
    pub const fn to_epoch_days(&self) -> i32 {
        self.days
    }

    /// The days from the last day of the year 0 to this date.
    #[must_use]
    pub const fn num_days_from_ce(&self) -> i32 {
        self.days + DAYS_FROM_CE_TO_EPOCH
    }

    /// The year, the month and the day of the date.
    fn parts(&self) -> (i32, u32, u32) {
        let (year, month, day) = civil_from_days(i64::from(self.days));
        // A date within the bounds has a year of 32 bits, and a month and a day are small and positive.
        (year as i32, month as u32, day as u32)
    }

    /// The year of the date.
    #[must_use]
    pub fn year(&self) -> i32 {
        self.parts().0
    }

    /// The month of the date, from 1.
    #[must_use]
    pub fn month(&self) -> u32 {
        self.parts().1
    }

    /// The day of the month, from 1.
    #[must_use]
    pub fn day(&self) -> u32 {
        self.parts().2
    }

    /// The day of the year, from 1.
    #[must_use]
    pub fn ordinal(&self) -> u32 {
        let first = days_from_civil(i64::from(self.year()), 1, 1);
        (i64::from(self.days) - first + 1) as u32
    }

    /// This date with a time of day.
    #[must_use]
    pub const fn and_time(&self, time: NaiveTime) -> NaiveDateTime {
        NaiveDateTime::new(*self, time)
    }

    /// This date at an hour, a minute and a second, when they are a time of day.
    #[must_use]
    pub fn and_hms_opt(&self, hour: u32, minute: u32, second: u32) -> Option<NaiveDateTime> {
        NaiveTime::from_hms_opt(hour, minute, second).map(|time| self.and_time(time))
    }

    /// As [`Self::and_hms_opt`], with milliseconds.
    #[must_use]
    pub fn and_hms_milli_opt(
        &self,
        hour: u32,
        minute: u32,
        second: u32,
        milli: u32,
    ) -> Option<NaiveDateTime> {
        NaiveTime::from_hms_milli_opt(hour, minute, second, milli).map(|time| self.and_time(time))
    }

    /// As [`Self::and_hms_opt`], with microseconds.
    #[must_use]
    pub fn and_hms_micro_opt(
        &self,
        hour: u32,
        minute: u32,
        second: u32,
        micro: u32,
    ) -> Option<NaiveDateTime> {
        NaiveTime::from_hms_micro_opt(hour, minute, second, micro).map(|time| self.and_time(time))
    }

    /// As [`Self::and_hms_opt`], with nanoseconds.
    #[must_use]
    pub fn and_hms_nano_opt(
        &self,
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
    ) -> Option<NaiveDateTime> {
        NaiveTime::from_hms_nano_opt(hour, minute, second, nano).map(|time| self.and_time(time))
    }

    /// The date so many days away, when it is within the bounds.
    pub(crate) fn moved(&self, days: i64) -> Option<Self> {
        let days = i32::try_from(days).ok()?;
        Self::from_epoch_days(self.days.checked_add(days)?)
    }

    /// The date the whole days of a duration after this one, when it is within the bounds.
    #[must_use]
    pub fn checked_add_signed(&self, duration: TimeDelta) -> Option<Self> {
        self.moved(duration.num_days())
    }

    /// The date the whole days of a duration before this one, when it is within the bounds.
    #[must_use]
    pub fn checked_sub_signed(&self, duration: TimeDelta) -> Option<Self> {
        self.moved(duration.num_days().checked_neg()?)
    }

    /// The date so many days after this one, when it is within the bounds.
    #[must_use]
    pub fn checked_add_days(&self, days: Days) -> Option<Self> {
        self.moved(i64::try_from(days.0).ok()?)
    }

    /// The date so many days before this one, when it is within the bounds.
    #[must_use]
    pub fn checked_sub_days(&self, days: Days) -> Option<Self> {
        self.moved(i64::try_from(days.0).ok()?.checked_neg()?)
    }

    /// The same day of the month so many months away, or the last day of that month when it is shorter.
    fn moved_months(&self, months: i64) -> Option<Self> {
        let (year, month, day) = self.parts();
        let count = i64::from(year) * MONTHS_OF_YEAR + i64::from(month) - 1 + months;
        let (year, month) =
            (count.div_euclid(MONTHS_OF_YEAR), count.rem_euclid(MONTHS_OF_YEAR) + 1);
        let day = i64::from(day).min(month_len(year, month));
        Self::from_ymd_opt(i32::try_from(year).ok()?, month as u32, day as u32)
    }

    /// The date so many months after this one, when it is within the bounds.
    #[must_use]
    pub fn checked_add_months(&self, months: Months) -> Option<Self> {
        self.moved_months(i64::from(months.0))
    }

    /// The date so many months before this one, when it is within the bounds.
    #[must_use]
    pub fn checked_sub_months(&self, months: Months) -> Option<Self> {
        self.moved_months(-i64::from(months.0))
    }

    /// The days from another date to this one, as a duration.
    #[must_use]
    pub const fn signed_duration_since(self, other: Self) -> TimeDelta {
        TimeDelta::days(self.days as i64 - other.days as i64)
    }
}

/// The days from another date to this one, as a duration.
impl std::ops::Sub for NaiveDate {
    type Output = TimeDelta;

    fn sub(self, other: Self) -> TimeDelta {
        self.signed_duration_since(other)
    }
}

/// The year with four digits, or with its sign and five or more when it is not from 0 to 9999, then the month and
/// the day with two.
impl fmt::Debug for NaiveDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.parts();
        if (0..=9999).contains(&year) {
            write!(f, "{year:04}-{month:02}-{day:02}")
        } else {
            write!(f, "{year:+05}-{month:02}-{day:02}")
        }
    }
}

impl fmt::Display for NaiveDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// A day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl Weekday {
    /// The days of the week in the order the calendar counts them from a day number: Sunday first.
    const FROM_SUNDAY: [Weekday; 7] =
        [Self::Sun, Self::Mon, Self::Tue, Self::Wed, Self::Thu, Self::Fri, Self::Sat];

    /// The days since the last Monday: 0 for a Monday and 6 for a Sunday.
    #[must_use]
    pub fn num_days_from_monday(&self) -> u32 {
        (self.num_days_from_sunday() + 6) % 7
    }

    /// The days from the last `other` day of the week to this one: 0 when it is that day.
    #[must_use]
    pub fn days_since(&self, other: Weekday) -> u32 {
        (self.num_days_from_monday() + 7 - other.num_days_from_monday()) % 7
    }

    /// The days since the last Sunday: 0 for a Sunday and 6 for a Saturday.
    #[must_use]
    pub fn num_days_from_sunday(&self) -> u32 {
        match self {
            Self::Sun => 0,
            Self::Mon => 1,
            Self::Tue => 2,
            Self::Wed => 3,
            Self::Thu => 4,
            Self::Fri => 5,
            Self::Sat => 6,
        }
    }
}

/// The week of a date in the calendar of weeks of ISO 8601, whose year starts on the Monday of the week that has
/// the fourth of January.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IsoWeek {
    year: i32,
    week: u32,
}

impl IsoWeek {
    /// The year the week belongs to, which near the first of January may not be the date's.
    #[must_use]
    pub fn year(&self) -> i32 {
        self.year
    }

    /// The week of that year, from 1 to 53.
    #[must_use]
    pub fn week(&self) -> u32 {
        self.week
    }
}

/// What has a date in the Gregorian calendar.
pub trait Datelike {
    /// The year.
    fn year(&self) -> i32;
    /// The month, from 1.
    fn month(&self) -> u32;
    /// The day of the month, from 1.
    fn day(&self) -> u32;
    /// The day of the year, from 1.
    fn ordinal(&self) -> u32;
    /// The day of the week.
    fn weekday(&self) -> Weekday;
    /// The week in the calendar of weeks.
    fn iso_week(&self) -> IsoWeek;

    /// The quarter of the year, from 1 to 4.
    fn quarter(&self) -> u32 {
        (self.month() - 1) / 3 + 1
    }
}

/// A day by its number from 1970-01-01, which may be a day past the bounds of the dates: the one the clocks of a
/// zone show at an instant next to the first or the last date.
#[derive(Debug, Clone, Copy)]
pub(super) struct Day(pub(super) i64);

impl Datelike for Day {
    fn year(&self) -> i32 {
        // A day within a day of the bounds of the dates has a year of 32 bits.
        civil_from_days(self.0).0 as i32
    }

    fn month(&self) -> u32 {
        civil_from_days(self.0).1 as u32
    }

    fn day(&self) -> u32 {
        civil_from_days(self.0).2 as u32
    }

    fn ordinal(&self) -> u32 {
        let first = days_from_civil(civil_from_days(self.0).0, 1, 1);
        (self.0 - first + 1) as u32
    }

    fn weekday(&self) -> Weekday {
        Weekday::FROM_SUNDAY[teseladb_tz::civil::weekday(self.0) as usize]
    }

    fn iso_week(&self) -> IsoWeek {
        let (year, week) = teseladb_tz::civil::iso_week(self.0);
        IsoWeek { year: year as i32, week: week as u32 }
    }
}

impl Datelike for NaiveDate {
    fn year(&self) -> i32 {
        NaiveDate::year(self)
    }

    fn month(&self) -> u32 {
        NaiveDate::month(self)
    }

    fn day(&self) -> u32 {
        NaiveDate::day(self)
    }

    fn ordinal(&self) -> u32 {
        NaiveDate::ordinal(self)
    }

    fn weekday(&self) -> Weekday {
        Day(i64::from(self.days)).weekday()
    }

    fn iso_week(&self) -> IsoWeek {
        Day(i64::from(self.days)).iso_week()
    }
}
