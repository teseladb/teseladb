//! A date with a time of day, without a zone.

use std::fmt;

use super::{Days, Months, NaiveDate, NaiveTime, TimeDelta};

/// A date and a time of day. Its default is the first instant of 1970.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveDateTime {
    date: NaiveDate,
    time: NaiveTime,
}

impl NaiveDateTime {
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
    pub fn signed_duration_since(&self, other: Self) -> TimeDelta {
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
