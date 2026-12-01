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

    /// The next date, when there is one.
    #[must_use]
    pub const fn succ_opt(&self) -> Option<Self> {
        Self::from_epoch_days(self.days + 1)
    }

    /// The date before, when there is one.
    #[must_use]
    pub const fn pred_opt(&self) -> Option<Self> {
        Self::from_epoch_days(self.days - 1)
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

    /// The date a day after this one when `days` is positive, a day before when it is negative, this one when it is
    /// zero, allowed one day past the first or the last date: the date of the local time of an instant on one of
    /// them. Only [`NaiveDateTime`]'s local times make such a date; every other date is within the bounds.
    pub(crate) const fn one_day_past_bounds(&self, days: i64) -> Self {
        // The date of a local time is at most a day from the date of its instant: the sign of `days` is the step.
        let step = if days < 0 {
            -1
        } else if days > 0 {
            1
        } else {
            0
        };
        // The bounds are far from those of 32 bits, so a day more or less stays a day number.
        Self { days: self.days + step }
    }

    /// The date so many days from this one, when it is within the bounds.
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

    /// The same day and month of another year, when that year has it.
    fn with_year(&self, year: i32) -> Option<Self>
    where
        Self: Sized;

    /// The same day of another month, from 1, when that month has it.
    fn with_month(&self, month: u32) -> Option<Self>
    where
        Self: Sized;

    /// The same day of another month, from 0, when that month has it.
    fn with_month0(&self, month0: u32) -> Option<Self>
    where
        Self: Sized,
    {
        self.with_month(month0.checked_add(1)?)
    }

    /// Another day of the same month, from 1, when the month has it.
    fn with_day(&self, day: u32) -> Option<Self>
    where
        Self: Sized;

    /// Another day of the same month, from 0, when the month has it.
    fn with_day0(&self, day0: u32) -> Option<Self>
    where
        Self: Sized,
    {
        self.with_day(day0.checked_add(1)?)
    }

    /// Another day of the same year, from 1, when the year has it.
    fn with_ordinal(&self, ordinal: u32) -> Option<Self>
    where
        Self: Sized;

    /// The days from the last day of the year 0: the first of January of the year 1 is day 1.
    fn num_days_from_ce(&self) -> i32 {
        let first =
            days_from_civil(i64::from(self.year()), 1, 1) + i64::from(DAYS_FROM_CE_TO_EPOCH);
        // A date the calendar of the columns reaches is within 32 bits of the first year.
        (first + i64::from(self.ordinal()) - 1) as i32
    }
}

/// The day number of a year, a month and a day, when the calendar has that day.
fn checked_days(year: i64, month: i64, day: i64) -> Option<i64> {
    ((1..=MONTHS_OF_YEAR).contains(&month) && day >= 1 && day <= month_len(year, month))
        .then(|| days_from_civil(year, month, day))
}

/// The day number of a day of a year, from 1, when the year has it.
fn checked_ordinal(year: i64, ordinal: u32) -> Option<i64> {
    let first = days_from_civil(year, 1, 1);
    let length = days_from_civil(year + 1, 1, 1) - first;
    (ordinal >= 1 && i64::from(ordinal) <= length).then(|| first + i64::from(ordinal) - 1)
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

    fn with_year(&self, year: i32) -> Option<Self> {
        let (_, month, day) = civil_from_days(self.0);
        checked_days(i64::from(year), month, day).map(Day)
    }

    fn with_month(&self, month: u32) -> Option<Self> {
        let (year, _, day) = civil_from_days(self.0);
        checked_days(year, i64::from(month), day).map(Day)
    }

    fn with_day(&self, day: u32) -> Option<Self> {
        let (year, month, _) = civil_from_days(self.0);
        checked_days(year, month, i64::from(day)).map(Day)
    }

    fn with_ordinal(&self, ordinal: u32) -> Option<Self> {
        checked_ordinal(civil_from_days(self.0).0, ordinal).map(Day)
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

    fn with_year(&self, year: i32) -> Option<Self> {
        Self::from_ymd_opt(year, self.month(), self.day())
    }

    fn with_month(&self, month: u32) -> Option<Self> {
        Self::from_ymd_opt(self.year(), month, self.day())
    }

    fn with_day(&self, day: u32) -> Option<Self> {
        Self::from_ymd_opt(self.year(), self.month(), day)
    }

    fn with_ordinal(&self, ordinal: u32) -> Option<Self> {
        let days = checked_ordinal(i64::from(self.year()), ordinal)?;
        Self::from_epoch_days(i32::try_from(days).ok()?)
    }

    fn num_days_from_ce(&self) -> i32 {
        NaiveDate::num_days_from_ce(self)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{Datelike, Day, NaiveDate};

    /// The day number of a date of the calendar.
    fn number(year: i32, month: u32, day: u32) -> i64 {
        let date = NaiveDate::from_ymd_opt(year, month, day).expect("a date of the calendar");
        i64::from(date.to_epoch_days())
    }

    fn number_of(day: Option<Day>) -> Option<i64> {
        day.map(|day| day.0)
    }

    #[test]
    fn a_day_moves_to_another_year_month_or_day_only_when_the_calendar_has_it() {
        let leap_day = Day(number(2024, 2, 29));
        assert_eq!(number_of(leap_day.with_year(2028)), Some(number(2028, 2, 29)));
        assert_eq!(number_of(leap_day.with_year(2023)), None);
        assert_eq!(number_of(leap_day.with_month(3)), Some(number(2024, 3, 29)));
        assert_eq!(number_of(leap_day.with_month(0)), None);
        assert_eq!(number_of(leap_day.with_month(13)), None);
        assert_eq!(number_of(leap_day.with_day(1)), Some(number(2024, 2, 1)));
        assert_eq!(number_of(leap_day.with_day(0)), None);
        assert_eq!(number_of(leap_day.with_day(30)), None);
        assert_eq!(number_of(leap_day.with_month0(0)), Some(number(2024, 1, 29)));
        assert_eq!(number_of(leap_day.with_day0(u32::MAX)), None);
    }

    #[test]
    fn a_day_moves_to_another_day_of_its_year_only_when_the_year_has_it() {
        let common_year = Day(number(2023, 6, 1));
        assert_eq!(number_of(common_year.with_ordinal(1)), Some(number(2023, 1, 1)));
        assert_eq!(number_of(common_year.with_ordinal(365)), Some(number(2023, 12, 31)));
        assert_eq!(number_of(common_year.with_ordinal(366)), None);
        assert_eq!(number_of(common_year.with_ordinal(0)), None);
    }

    #[test]
    fn a_day_counts_its_days_from_the_common_era() {
        assert_eq!(Day(0).num_days_from_ce(), NaiveDate::EPOCH.num_days_from_ce());
        assert_eq!(Day(number(1, 1, 1)).num_days_from_ce(), 1);
    }
}
