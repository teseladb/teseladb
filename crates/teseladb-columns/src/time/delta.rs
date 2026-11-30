//! Lengths of time: a duration to the nanosecond, and counts of days and of months for the arithmetic of dates.

use std::ops::{Add, Neg, Sub};

use super::{NANOS_OF_SECOND, SECONDS_OF_DAY};

const MILLIS_OF_SECOND: i64 = 1_000;
const MICROS_OF_SECOND: i64 = 1_000_000;
const SECONDS_OF_MINUTE: i64 = 60;
const SECONDS_OF_HOUR: i64 = 3_600;
const NANOS_OF_MILLI: i32 = 1_000_000;
const NANOS_OF_MICRO: i32 = 1_000;

/// A length of time with a sign, to the nanosecond. The longest is the milliseconds a 64-bit integer counts, and
/// the shortest its opposite.
///
/// It is kept as whole seconds, rounded down, and the nanoseconds past them, which are never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeDelta {
    secs: i64,
    nanos: i32,
}

/// The name the brought code knows a [`TimeDelta`] by.
pub type Duration = TimeDelta;

/// A number of whole days, to move a date by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Days(pub(crate) u64);

impl Days {
    /// So many days.
    #[must_use]
    pub const fn new(days: u64) -> Self {
        Self(days)
    }
}

/// A number of whole months, to move a date by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Months(pub(crate) u32);

impl Months {
    /// So many months.
    #[must_use]
    pub const fn new(months: u32) -> Self {
        Self(months)
    }

    /// The number of months.
    #[must_use]
    pub const fn as_u32(&self) -> u32 {
        self.0
    }
}

/// The quotient rounded down and what is left, which is never negative.
const fn floor_parts(value: i64, unit: i64) -> (i64, i64) {
    (value.div_euclid(unit), value.rem_euclid(unit))
}

impl TimeDelta {
    /// The longest duration.
    pub const MAX: Self = Self {
        secs: i64::MAX / MILLIS_OF_SECOND,
        nanos: (i64::MAX % MILLIS_OF_SECOND) as i32 * NANOS_OF_MILLI,
    };
    /// The shortest duration: the opposite of the longest.
    pub const MIN: Self = Self {
        secs: -i64::MAX / MILLIS_OF_SECOND - 1,
        nanos: NANOS_OF_SECOND + (-i64::MAX % MILLIS_OF_SECOND) as i32 * NANOS_OF_MILLI,
    };

    /// The duration of its seconds and of the nanoseconds past them, when it is within the bounds.
    const fn new(secs: i64, nanos: i32) -> Option<Self> {
        let made = Self { secs, nanos };
        if secs < Self::MIN.secs
            || secs > Self::MAX.secs
            || (secs == Self::MAX.secs && nanos > Self::MAX.nanos)
            || (secs == Self::MIN.secs && nanos < Self::MIN.nanos)
        {
            return None;
        }
        Some(made)
    }

    /// No time at all.
    #[must_use]
    pub const fn zero() -> Self {
        Self { secs: 0, nanos: 0 }
    }

    /// Whether it is no time at all.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.secs == 0 && self.nanos == 0
    }

    /// So many days, when they are within the bounds.
    #[must_use]
    pub const fn try_days(days: i64) -> Option<Self> {
        match days.checked_mul(SECONDS_OF_DAY) {
            Some(seconds) => Self::try_seconds(seconds),
            None => None,
        }
    }

    /// So many days.
    ///
    /// # Panics
    ///
    /// When they are out of the bounds.
    #[must_use]
    pub const fn days(days: i64) -> Self {
        Self::try_days(days).expect("TimeDelta::days out of bounds")
    }

    /// So many hours, when they are within the bounds.
    #[must_use]
    pub const fn try_hours(hours: i64) -> Option<Self> {
        match hours.checked_mul(SECONDS_OF_HOUR) {
            Some(seconds) => Self::try_seconds(seconds),
            None => None,
        }
    }

    /// So many hours.
    ///
    /// # Panics
    ///
    /// When they are out of the bounds.
    #[must_use]
    pub const fn hours(hours: i64) -> Self {
        Self::try_hours(hours).expect("TimeDelta::hours out of bounds")
    }

    /// So many minutes, when they are within the bounds.
    #[must_use]
    pub const fn try_minutes(minutes: i64) -> Option<Self> {
        match minutes.checked_mul(SECONDS_OF_MINUTE) {
            Some(seconds) => Self::try_seconds(seconds),
            None => None,
        }
    }

    /// So many minutes.
    ///
    /// # Panics
    ///
    /// When they are out of the bounds.
    #[must_use]
    pub const fn minutes(minutes: i64) -> Self {
        Self::try_minutes(minutes).expect("TimeDelta::minutes out of bounds")
    }

    /// So many seconds, when they are within the bounds.
    #[must_use]
    pub const fn try_seconds(seconds: i64) -> Option<Self> {
        Self::new(seconds, 0)
    }

    /// So many seconds.
    ///
    /// # Panics
    ///
    /// When they are out of the bounds.
    #[must_use]
    pub const fn seconds(seconds: i64) -> Self {
        Self::try_seconds(seconds).expect("TimeDelta::seconds out of bounds")
    }

    /// So many milliseconds, when they are within the bounds: every count but the smallest of a 64-bit integer.
    #[must_use]
    pub const fn try_milliseconds(milliseconds: i64) -> Option<Self> {
        let (secs, millis) = floor_parts(milliseconds, MILLIS_OF_SECOND);
        Self::new(secs, millis as i32 * NANOS_OF_MILLI)
    }

    /// So many milliseconds.
    ///
    /// # Panics
    ///
    /// When they are out of the bounds.
    #[must_use]
    pub const fn milliseconds(milliseconds: i64) -> Self {
        Self::try_milliseconds(milliseconds).expect("TimeDelta::milliseconds out of bounds")
    }

    /// So many microseconds: every count is within the bounds.
    #[must_use]
    pub const fn microseconds(microseconds: i64) -> Self {
        let (secs, micros) = floor_parts(microseconds, MICROS_OF_SECOND);
        Self { secs, nanos: micros as i32 * NANOS_OF_MICRO }
    }

    /// So many nanoseconds: every count is within the bounds.
    #[must_use]
    pub const fn nanoseconds(nanoseconds: i64) -> Self {
        let (secs, nanos) = floor_parts(nanoseconds, NANOS_OF_SECOND as i64);
        Self { secs, nanos: nanos as i32 }
    }

    /// The whole days of the duration, towards zero.
    #[must_use]
    pub const fn num_days(&self) -> i64 {
        self.num_seconds() / SECONDS_OF_DAY
    }

    /// The whole hours of the duration, towards zero.
    #[must_use]
    pub const fn num_hours(&self) -> i64 {
        self.num_seconds() / SECONDS_OF_HOUR
    }

    /// The whole minutes of the duration, towards zero.
    #[must_use]
    pub const fn num_minutes(&self) -> i64 {
        self.num_seconds() / SECONDS_OF_MINUTE
    }

    /// The whole seconds of the duration, towards zero.
    #[must_use]
    pub const fn num_seconds(&self) -> i64 {
        // The seconds are kept rounded down: a negative duration with a fraction is one second nearer to zero.
        if self.secs < 0 && self.nanos > 0 { self.secs + 1 } else { self.secs }
    }

    /// The nanoseconds past the whole seconds, with the sign of the duration.
    #[must_use]
    pub const fn subsec_nanos(&self) -> i32 {
        if self.secs < 0 && self.nanos > 0 { self.nanos - NANOS_OF_SECOND } else { self.nanos }
    }

    /// The whole milliseconds of the duration, towards zero.
    #[must_use]
    pub const fn num_milliseconds(&self) -> i64 {
        self.num_seconds() * MILLIS_OF_SECOND + (self.subsec_nanos() / NANOS_OF_MILLI) as i64
    }

    /// The whole microseconds of the duration, towards zero, when a 64-bit integer counts them.
    #[must_use]
    pub const fn num_microseconds(&self) -> Option<i64> {
        match self.num_seconds().checked_mul(MICROS_OF_SECOND) {
            Some(micros) => micros.checked_add((self.subsec_nanos() / NANOS_OF_MICRO) as i64),
            None => None,
        }
    }

    /// The nanoseconds of the duration, when a 64-bit integer counts them.
    #[must_use]
    pub const fn num_nanoseconds(&self) -> Option<i64> {
        match self.num_seconds().checked_mul(NANOS_OF_SECOND as i64) {
            Some(nanos) => nanos.checked_add(self.subsec_nanos() as i64),
            None => None,
        }
    }

    /// The sum of two durations, when it is within the bounds.
    #[must_use]
    pub const fn checked_add(&self, other: &Self) -> Option<Self> {
        let carry = (self.nanos + other.nanos >= NANOS_OF_SECOND) as i32;
        match self.secs.checked_add(other.secs) {
            Some(secs) => match secs.checked_add(carry as i64) {
                Some(secs) => Self::new(secs, self.nanos + other.nanos - carry * NANOS_OF_SECOND),
                None => None,
            },
            None => None,
        }
    }

    /// The difference of two durations, when it is within the bounds.
    #[must_use]
    pub const fn checked_sub(&self, other: &Self) -> Option<Self> {
        let borrow = (self.nanos < other.nanos) as i32;
        match self.secs.checked_sub(other.secs) {
            Some(secs) => match secs.checked_sub(borrow as i64) {
                Some(secs) => Self::new(secs, self.nanos - other.nanos + borrow * NANOS_OF_SECOND),
                None => None,
            },
            None => None,
        }
    }
}

impl Add for TimeDelta {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        self.checked_add(&other).expect("`TimeDelta + TimeDelta` overflowed")
    }
}

impl Sub for TimeDelta {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        self.checked_sub(&other).expect("`TimeDelta - TimeDelta` overflowed")
    }
}

impl Neg for TimeDelta {
    type Output = Self;

    fn neg(self) -> Self {
        // The bounds are opposite, so the opposite of a duration is always one.
        if self.nanos == 0 {
            Self { secs: -self.secs, nanos: 0 }
        } else {
            Self { secs: -self.secs - 1, nanos: NANOS_OF_SECOND - self.nanos }
        }
    }
}

/// A duration as ISO 8601 writes one in seconds: `PT90.5S`, `P0D` when it is empty, and a `-` before a negative
/// one, which the standard does not have.
impl std::fmt::Display for TimeDelta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (length, sign) = if self.secs < 0 { (-*self, "-") } else { (*self, "") };
        if length.secs == 0 && length.nanos == 0 {
            return write!(f, "{sign}P0D");
        }
        write!(f, "{sign}PT{}", length.secs)?;
        if length.nanos > 0 {
            // The fraction without the zeros at its end.
            let text = format!("{:09}", length.nanos);
            write!(f, ".{}", text.trim_end_matches('0'))?;
        }
        f.write_str("S")
    }
}
