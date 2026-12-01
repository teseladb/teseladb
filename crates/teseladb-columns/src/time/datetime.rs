//! A date with a time of day, without a zone.

use std::fmt;

use super::{DateTime, Days, LocalResult, Months, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};

/// A date and a time of day. Its default is the first instant of 1970.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveDateTime {
    date: NaiveDate,
    time: NaiveTime,
}

impl NaiveDateTime {
    /// The first date and time there is.
    pub const MIN: Self = Self { date: NaiveDate::MIN, time: NaiveTime::MIN };
    /// The last date and time there is.
    pub const MAX: Self = Self { date: NaiveDate::MAX, time: NaiveTime::MAX };

    /// A date at a time of day.
    #[must_use]
    pub const fn new(date: NaiveDate, time: NaiveTime) -> Self {
        Self { date, time }
    }

    /// The date.
    #[must_use]
    pub const fn date(&self) -> NaiveDate {
        self.date
    }

    /// The time of day.
    #[must_use]
    pub const fn time(&self) -> NaiveTime {
        self.time
    }

    /// This date and time as an instant: it is taken to be in UTC.
    #[must_use]
    pub const fn and_utc(&self) -> DateTime<Utc> {
        DateTime::from_naive_utc_and_offset(*self, Utc)
    }

    /// The instants this date and time may be as a local time of a zone.
    #[must_use]
    pub fn and_local_timezone<Tz: TimeZone>(&self, zone: Tz) -> LocalResult<DateTime<Tz>> {
        zone.from_local_datetime(self)
    }

    /// The date and time so many whole seconds away, with the fraction it has, when the date is within its
    /// bounds: how the offset of a zone moves between UTC and a local time.
    pub(crate) fn shifted(&self, seconds: i32) -> Option<Self> {
        let (time, days) = self.time.shifted(seconds);
        Some(Self { date: self.date.moved(days)?, time })
    }

    /// The date and time so many seconds away, less than a day either way, its date allowed one day past the first
    /// or the last date: the local time of an instant on the first or the last date, which the reference reads the
    /// same way instead of failing.
    pub(crate) fn overflowing_shifted(&self, seconds: i32) -> Self {
        let (time, days) = self.time.shifted(seconds);
        Self { date: self.date.one_day_past_bounds(days), time }
    }

    /// The date and time an offset later, when the date is within its bounds: the local time of a time of UTC.
    #[must_use]
    pub fn checked_add_offset(&self, offset: super::FixedOffset) -> Option<Self> {
        self.shifted(offset.local_minus_utc())
    }

    /// The date and time an offset earlier, when the date is within its bounds: the time of UTC of a local time.
    #[must_use]
    pub fn checked_sub_offset(&self, offset: super::FixedOffset) -> Option<Self> {
        self.shifted(-offset.local_minus_utc())
    }

    /// The date and time a duration after this one, when the date is within its bounds.
    #[must_use]
    pub fn checked_add_signed(&self, duration: TimeDelta) -> Option<Self> {
        let (time, days_in_seconds) = self.time.overflowing_add_signed(duration);
        let date = self.date.checked_add_signed(TimeDelta::try_seconds(days_in_seconds)?)?;
        Some(Self { date, time })
    }

    /// The date and time a duration before this one, when the date is within its bounds.
    #[must_use]
    pub fn checked_sub_signed(&self, duration: TimeDelta) -> Option<Self> {
        self.checked_add_signed(-duration)
    }

    /// The same time so many days later, when the date is within its bounds.
    #[must_use]
    pub fn checked_add_days(&self, days: Days) -> Option<Self> {
        Some(Self { date: self.date.checked_add_days(days)?, time: self.time })
    }

    /// The same time so many days earlier, when the date is within its bounds.
    #[must_use]
    pub fn checked_sub_days(&self, days: Days) -> Option<Self> {
        Some(Self { date: self.date.checked_sub_days(days)?, time: self.time })
    }

    /// The same time so many months later, when the date is within its bounds.
    #[must_use]
    pub fn checked_add_months(&self, months: Months) -> Option<Self> {
        Some(Self { date: self.date.checked_add_months(months)?, time: self.time })
    }

    /// The same time so many months earlier, when the date is within its bounds.
    #[must_use]
    pub fn checked_sub_months(&self, months: Months) -> Option<Self> {
        Some(Self { date: self.date.checked_sub_months(months)?, time: self.time })
    }

    /// The duration from another date and time to this one.
    #[must_use]
    pub fn signed_duration_since(self, other: Self) -> TimeDelta {
        self.date.signed_duration_since(other.date) + self.time.signed_duration_since(other.time)
    }
}

/// The date and the time with a `T` between them.
impl fmt::Debug for NaiveDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}T{:?}", self.date, self.time)
    }
}

/// The date and the time with a space between them.
impl fmt::Display for NaiveDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.date, self.time)
    }
}

impl super::Datelike for NaiveDateTime {
    fn year(&self) -> i32 {
        self.date.year()
    }

    fn month(&self) -> u32 {
        self.date.month()
    }

    fn day(&self) -> u32 {
        self.date.day()
    }

    fn ordinal(&self) -> u32 {
        self.date.ordinal()
    }

    fn weekday(&self) -> super::Weekday {
        super::Datelike::weekday(&self.date)
    }

    fn iso_week(&self) -> super::IsoWeek {
        super::Datelike::iso_week(&self.date)
    }

    fn with_year(&self, year: i32) -> Option<Self> {
        Some(Self::new(super::Datelike::with_year(&self.date, year)?, self.time))
    }

    fn with_month(&self, month: u32) -> Option<Self> {
        Some(Self::new(super::Datelike::with_month(&self.date, month)?, self.time))
    }

    fn with_day(&self, day: u32) -> Option<Self> {
        Some(Self::new(super::Datelike::with_day(&self.date, day)?, self.time))
    }

    fn with_ordinal(&self, ordinal: u32) -> Option<Self> {
        Some(Self::new(super::Datelike::with_ordinal(&self.date, ordinal)?, self.time))
    }
}

impl super::Timelike for NaiveDateTime {
    fn hour(&self) -> u32 {
        self.time.hour()
    }

    fn minute(&self) -> u32 {
        self.time.minute()
    }

    fn second(&self) -> u32 {
        self.time.second()
    }

    fn nanosecond(&self) -> u32 {
        self.time.nanosecond()
    }

    fn num_seconds_from_midnight(&self) -> u32 {
        self.time.num_seconds_from_midnight()
    }

    fn with_hour(&self, hour: u32) -> Option<Self> {
        Some(Self::new(self.date, self.time.with_hour(hour)?))
    }

    fn with_minute(&self, minute: u32) -> Option<Self> {
        Some(Self::new(self.date, self.time.with_minute(minute)?))
    }

    fn with_second(&self, second: u32) -> Option<Self> {
        Some(Self::new(self.date, self.time.with_second(second)?))
    }

    fn with_nanosecond(&self, nanosecond: u32) -> Option<Self> {
        Some(Self::new(self.date, self.time.with_nanosecond(nanosecond)?))
    }
}

impl From<NaiveDate> for NaiveDateTime {
    /// The date at midnight.
    fn from(date: NaiveDate) -> Self {
        Self::new(date, NaiveTime::MIN)
    }
}

/// The date and time a duration after this one.
///
/// # Panics
///
/// When the date falls out of the dates there are.
impl std::ops::Add<TimeDelta> for NaiveDateTime {
    type Output = Self;

    fn add(self, duration: TimeDelta) -> Self {
        self.checked_add_signed(duration).expect("`NaiveDateTime + TimeDelta` overflowed")
    }
}

/// The date and time a duration before this one.
///
/// # Panics
///
/// When the date falls out of the dates there are.
impl std::ops::Sub<TimeDelta> for NaiveDateTime {
    type Output = Self;

    fn sub(self, duration: TimeDelta) -> Self {
        self.checked_sub_signed(duration).expect("`NaiveDateTime - TimeDelta` overflowed")
    }
}

/// The date and time in UTC of this local one at an offset.
///
/// # Panics
///
/// When the date falls out of the dates there are.
impl std::ops::Sub<super::FixedOffset> for NaiveDateTime {
    type Output = Self;

    fn sub(self, offset: super::FixedOffset) -> Self {
        self.shifted(-offset.local_minus_utc()).expect("`NaiveDateTime - FixedOffset` out of range")
    }
}
