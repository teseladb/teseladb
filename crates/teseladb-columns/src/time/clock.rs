//! A time of day, without a date or a zone.

use std::fmt;

use super::{NANOS_OF_SECOND, SECONDS_OF_DAY, TimeDelta};

const SECONDS_OF_MINUTE: u32 = 60;
const SECONDS_OF_HOUR: u32 = 3_600;
const HOURS_OF_DAY: u32 = 24;
const MINUTES_OF_HOUR: u32 = 60;
const NANOS_OF_MILLI: u32 = 1_000_000;
const NANOS_OF_MICRO: u32 = 1_000;
/// The nanoseconds of a second, as the fraction of a time counts them.
const SECOND: u32 = NANOS_OF_SECOND as u32;
/// The last second of a minute, the one a leap second comes after.
const LAST_SECOND: u32 = SECONDS_OF_MINUTE - 1;

/// The parts of a time of day.
pub trait Timelike {
    /// The hour, from 0 to 23.
    fn hour(&self) -> u32;
    /// The minute, from 0 to 59.
    fn minute(&self) -> u32;
    /// The second, from 0 to 59.
    fn second(&self) -> u32;
    /// The nanoseconds past the second. During a leap second they are a second or more.
    fn nanosecond(&self) -> u32;
    /// The seconds from midnight.
    fn num_seconds_from_midnight(&self) -> u32;

    /// The same time with another hour, when there is that time.
    fn with_hour(&self, hour: u32) -> Option<Self>
    where
        Self: Sized;
    /// The same time with another minute, when there is that time.
    fn with_minute(&self, minute: u32) -> Option<Self>
    where
        Self: Sized;
    /// The same time with another second, when there is that time.
    fn with_second(&self, second: u32) -> Option<Self>
    where
        Self: Sized;
    /// The same time with other nanoseconds past the second, when there is that time.
    fn with_nanosecond(&self, nanosecond: u32) -> Option<Self>
    where
        Self: Sized;

    /// Whether the hour is of the afternoon, and the hour as a clock of twelve shows it, from 1 to 12.
    fn hour12(&self) -> (bool, u32) {
        let hour = self.hour();
        (
            hour >= 12,
            match hour % 12 {
                0 => 12,
                hour => hour,
            },
        )
    }
}

/// A time of day, to the nanosecond.
///
/// The second a day may gain, the leap second, has no number of its own: it is the last second of a minute with a
/// fraction of a whole second or more.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveTime {
    secs: u32,
    frac: u32,
}

impl NaiveTime {
    /// Midnight, the first time of a day.
    pub const MIN: Self = Self { secs: 0, frac: 0 };
    /// The last nanosecond of a day that is not a leap second.
    pub const MAX: Self = Self { secs: 86_399, frac: 999_999_999 };

    /// The time of an hour, a minute and a second, when the day has it.
    #[must_use]
    pub const fn from_hms_opt(hour: u32, minute: u32, second: u32) -> Option<Self> {
        Self::from_hms_nano_opt(hour, minute, second, 0)
    }

    /// As [`Self::from_hms_opt`], with milliseconds.
    #[must_use]
    pub const fn from_hms_milli_opt(
        hour: u32,
        minute: u32,
        second: u32,
        milli: u32,
    ) -> Option<Self> {
        match milli.checked_mul(NANOS_OF_MILLI) {
            Some(nano) => Self::from_hms_nano_opt(hour, minute, second, nano),
            None => None,
        }
    }

    /// As [`Self::from_hms_opt`], with microseconds.
    #[must_use]
    pub const fn from_hms_micro_opt(
        hour: u32,
        minute: u32,
        second: u32,
        micro: u32,
    ) -> Option<Self> {
        match micro.checked_mul(NANOS_OF_MICRO) {
            Some(nano) => Self::from_hms_nano_opt(hour, minute, second, nano),
            None => None,
        }
    }

    /// As [`Self::from_hms_opt`], with nanoseconds: a second or more of them only in the last second of a minute.
    #[must_use]
    pub const fn from_hms_nano_opt(hour: u32, minute: u32, second: u32, nano: u32) -> Option<Self> {
        if hour >= HOURS_OF_DAY || minute >= MINUTES_OF_HOUR || second >= SECONDS_OF_MINUTE {
            return None;
        }
        Self::from_num_seconds_from_midnight_opt(
            hour * SECONDS_OF_HOUR + minute * SECONDS_OF_MINUTE + second,
            nano,
        )
    }

    /// The time so many seconds from midnight and nanoseconds past them, when the day has it.
    #[must_use]
    pub const fn from_num_seconds_from_midnight_opt(secs: u32, nano: u32) -> Option<Self> {
        if secs >= SECONDS_OF_DAY as u32
            || nano >= 2 * SECOND
            || (nano >= SECOND && secs % SECONDS_OF_MINUTE != LAST_SECOND)
        {
            return None;
        }
        Some(Self { secs, frac: nano })
    }

    /// This time so many whole seconds away, around the day, with the fraction it has, and the days it went
    /// past, which are negative when it went back. It is how an offset moves a time: a leap second stays one.
    pub(crate) fn shifted(&self, seconds: i32) -> (Self, i64) {
        let moved = i64::from(self.secs) + i64::from(seconds);
        let of_day = moved.rem_euclid(SECONDS_OF_DAY);
        (Self { secs: of_day as u32, frac: self.frac }, moved.div_euclid(SECONDS_OF_DAY))
    }

    /// This time a duration later, around the day, and the seconds of the whole days it went past, which are
    /// negative when it went back.
    pub(crate) fn overflowing_add_signed(&self, duration: TimeDelta) -> (Self, i64) {
        let (mut secs, mut frac) = (i64::from(self.secs), self.frac as i32);
        let (secs_to_add, frac_to_add) = (duration.num_seconds(), duration.subsec_nanos());
        if frac >= NANOS_OF_SECOND {
            // A leap second: a duration that stays inside it only moves its fraction, and one that leaves it
            // counts from the second after or from the second itself.
            if secs_to_add > 0 || (frac_to_add > 0 && frac >= 2 * NANOS_OF_SECOND - frac_to_add) {
                frac -= NANOS_OF_SECOND;
            } else if secs_to_add < 0 || frac + frac_to_add < NANOS_OF_SECOND {
                frac -= NANOS_OF_SECOND;
                secs += 1;
            } else {
                return (Self { secs: self.secs, frac: (frac + frac_to_add) as u32 }, 0);
            }
        }
        secs += secs_to_add;
        frac += frac_to_add;
        if frac < 0 {
            frac += NANOS_OF_SECOND;
            secs -= 1;
        } else if frac >= NANOS_OF_SECOND {
            frac -= NANOS_OF_SECOND;
            secs += 1;
        }
        let of_day = secs.rem_euclid(SECONDS_OF_DAY);
        (Self { secs: of_day as u32, frac: frac as u32 }, secs - of_day)
    }

    /// The duration from another time of the same day to this one.
    pub(crate) fn signed_duration_since(&self, other: Self) -> TimeDelta {
        // A leap second between the two is one second more, which the difference of the seconds does not count.
        let leap = match self.secs.cmp(&other.secs) {
            std::cmp::Ordering::Greater => i64::from(other.frac >= SECOND),
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Less => -i64::from(self.frac >= SECOND),
        };
        TimeDelta::seconds(i64::from(self.secs) - i64::from(other.secs) + leap)
            + TimeDelta::nanoseconds(i64::from(self.frac) - i64::from(other.frac))
    }
}

impl Timelike for NaiveTime {
    fn hour(&self) -> u32 {
        self.secs / SECONDS_OF_HOUR
    }

    fn minute(&self) -> u32 {
        self.secs / SECONDS_OF_MINUTE % MINUTES_OF_HOUR
    }

    fn second(&self) -> u32 {
        self.secs % SECONDS_OF_MINUTE
    }

    fn nanosecond(&self) -> u32 {
        self.frac
    }

    fn with_hour(&self, hour: u32) -> Option<Self> {
        Self::from_hms_nano_opt(hour, self.minute(), self.second(), self.nanosecond())
    }

    fn with_minute(&self, minute: u32) -> Option<Self> {
        Self::from_hms_nano_opt(self.hour(), minute, self.second(), self.nanosecond())
    }

    fn with_second(&self, second: u32) -> Option<Self> {
        Self::from_hms_nano_opt(self.hour(), self.minute(), second, self.nanosecond())
    }

    fn with_nanosecond(&self, nanosecond: u32) -> Option<Self> {
        Self::from_hms_nano_opt(self.hour(), self.minute(), self.second(), nanosecond)
    }

    fn num_seconds_from_midnight(&self) -> u32 {
        self.secs
    }
}

/// The hour, the minute and the second with two digits, a leap second as the second 60, and the fraction with
/// the three, six or nine digits it needs.
impl fmt::Debug for NaiveTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (second, nano) = if self.frac >= SECOND {
            (self.second() + 1, self.frac - SECOND)
        } else {
            (self.second(), self.frac)
        };
        write!(f, "{:02}:{:02}:{second:02}", self.hour(), self.minute())?;
        if nano == 0 {
            Ok(())
        } else if nano % NANOS_OF_MILLI == 0 {
            write!(f, ".{:03}", nano / NANOS_OF_MILLI)
        } else if nano % NANOS_OF_MICRO == 0 {
            write!(f, ".{:06}", nano / NANOS_OF_MICRO)
        } else {
            write!(f, ".{nano:09}")
        }
    }
}

impl fmt::Display for NaiveTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}
