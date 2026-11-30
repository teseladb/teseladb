//! Zones: what turns an instant into a local time and back.

use std::fmt;

use super::{DateTime, NaiveDate, NaiveDateTime};

/// The seconds of a day, of an hour and of a minute, as an offset counts them.
const DAY: i32 = 86_400;
const HOUR: i32 = 3_600;
const MINUTE: i32 = 60;

/// The difference between a local time and UTC at some instant.
pub trait Offset: Sized + Clone + fmt::Debug {
    /// The difference as a fixed number of seconds.
    fn fix(&self) -> FixedOffset;
}

/// A zone: for an instant, the offset its local time has, and for a local time, the offsets it may have.
pub trait TimeZone: Sized + Clone {
    /// The offset the zone gives an instant.
    type Offset: Offset;

    /// The zone an offset came from.
    fn from_offset(offset: &Self::Offset) -> Self;

    /// The offsets a local time may have in the zone: none when its clocks skipped it, two when they showed it
    /// twice.
    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset>;

    /// The offset of the zone at an instant, given as its date and time in UTC.
    fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset;

    /// The instants a local time of the zone may be. One that falls out of the dates there are is none.
    #[expect(clippy::wrong_self_convention, reason = "the name the brought code calls it by")]
    fn from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<DateTime<Self>> {
        self.offset_from_local_datetime(local).and_then(|offset| {
            let utc = local.shifted(-offset.fix().local_minus_utc())?;
            Some(DateTime::from_naive_utc_and_offset(utc, offset))
        })
    }

    /// The instant of a date and time in UTC, read in the zone.
    #[expect(clippy::wrong_self_convention, reason = "the name the brought code calls it by")]
    fn from_utc_datetime(&self, utc: &NaiveDateTime) -> DateTime<Self> {
        DateTime::from_naive_utc_and_offset(*utc, self.offset_from_utc_datetime(utc))
    }

    /// The instants a date and time of the zone's clocks may be: none when the calendar or the zone does not have
    /// it, two when the clocks showed it twice.
    fn with_ymd_and_hms(
        &self,
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> LocalResult<DateTime<Self>> {
        match NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|date| date.and_hms_opt(hour, minute, second))
        {
            Some(local) => self.from_local_datetime(&local),
            None => LocalResult::None,
        }
    }

    /// The instant so many seconds and nanoseconds after the start of 1970, read in the zone; none when it is out
    /// of the dates there are or the nanoseconds pass a second.
    fn timestamp_opt(&self, seconds: i64, nanoseconds: u32) -> LocalResult<DateTime<Self>> {
        match DateTime::from_timestamp(seconds, nanoseconds) {
            Some(utc) => LocalResult::Single(self.from_utc_datetime(&utc.naive_utc())),
            None => LocalResult::None,
        }
    }

    /// The instant so many milliseconds after the start of 1970, read in the zone, when it is within the dates.
    fn timestamp_millis_opt(&self, milliseconds: i64) -> LocalResult<DateTime<Self>> {
        match DateTime::from_timestamp_millis(milliseconds) {
            Some(utc) => LocalResult::Single(self.from_utc_datetime(&utc.naive_utc())),
            None => LocalResult::None,
        }
    }

    /// The instant so many microseconds after the start of 1970, read in the zone, when it is within the dates.
    fn timestamp_micros(&self, microseconds: i64) -> LocalResult<DateTime<Self>> {
        match DateTime::from_timestamp_micros(microseconds) {
            Some(utc) => LocalResult::Single(self.from_utc_datetime(&utc.naive_utc())),
            None => LocalResult::None,
        }
    }

    /// The instant so many nanoseconds after the start of 1970, read in the zone: every count of 64 bits is one.
    fn timestamp_nanos(&self, nanoseconds: i64) -> DateTime<Self> {
        self.from_utc_datetime(&DateTime::from_timestamp_nanos(nanoseconds).naive_utc())
    }
}

/// What a local time is in a zone: no instant, one, or two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalResult<T> {
    /// The clocks of the zone skipped the local time.
    None,
    /// The local time is one instant.
    Single(T),
    /// The clocks of the zone showed the local time twice: the earlier instant and the later.
    Ambiguous(T, T),
}

impl<T> LocalResult<T> {
    /// The instant of a local time that is one.
    ///
    /// # Panics
    ///
    /// When the clocks of the zone skipped the local time or showed it twice.
    #[must_use]
    pub fn unwrap(self) -> T {
        match self {
            Self::Single(only) => only,
            Self::None => panic!("No such local time"),
            Self::Ambiguous(..) => panic!("Ambiguous local time"),
        }
    }

    /// The instant, when it is the only one.
    pub fn single(self) -> Option<T> {
        match self {
            Self::Single(only) => Some(only),
            Self::None | Self::Ambiguous(..) => None,
        }
    }

    /// The earliest instant, when there is any.
    pub fn earliest(self) -> Option<T> {
        match self {
            Self::Single(first) | Self::Ambiguous(first, _) => Some(first),
            Self::None => None,
        }
    }

    /// The latest instant, when there is any.
    pub fn latest(self) -> Option<T> {
        match self {
            Self::Single(last) | Self::Ambiguous(_, last) => Some(last),
            Self::None => None,
        }
    }

    /// The same result with each instant changed.
    pub fn map<U>(self, mut change: impl FnMut(T) -> U) -> LocalResult<U> {
        match self {
            Self::None => LocalResult::None,
            Self::Single(only) => LocalResult::Single(change(only)),
            Self::Ambiguous(first, last) => LocalResult::Ambiguous(change(first), change(last)),
        }
    }

    /// The same result with each instant changed by something that may have no answer, which leaves none.
    pub(crate) fn and_then<U>(self, mut change: impl FnMut(T) -> Option<U>) -> LocalResult<U> {
        match self {
            Self::None => LocalResult::None,
            Self::Single(only) => change(only).map_or(LocalResult::None, LocalResult::Single),
            Self::Ambiguous(first, last) => match (change(first), change(last)) {
                (Some(first), Some(last)) => LocalResult::Ambiguous(first, last),
                _ => LocalResult::None,
            },
        }
    }
}

/// An offset that is the same at every instant: so many seconds east of UTC, under a day either way.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedOffset {
    local_minus_utc: i32,
}

impl FixedOffset {
    /// The offset so many seconds east of UTC, when it is under a day.
    #[must_use]
    pub const fn east_opt(seconds: i32) -> Option<Self> {
        if -DAY < seconds && seconds < DAY { Some(Self { local_minus_utc: seconds }) } else { None }
    }

    /// The offset so many seconds west of UTC, when it is under a day.
    #[must_use]
    pub const fn west_opt(seconds: i32) -> Option<Self> {
        if -DAY < seconds && seconds < DAY {
            Some(Self { local_minus_utc: -seconds })
        } else {
            None
        }
    }

    /// The seconds a local time is ahead of UTC.
    #[must_use]
    pub const fn local_minus_utc(&self) -> i32 {
        self.local_minus_utc
    }

    /// The seconds UTC is ahead of a local time.
    #[must_use]
    pub const fn utc_minus_local(&self) -> i32 {
        -self.local_minus_utc
    }
}

/// The sign, the hours and the minutes, and the seconds when it has them.
impl fmt::Debug for FixedOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.local_minus_utc < 0 { '-' } else { '+' };
        let seconds = self.local_minus_utc.abs();
        write!(f, "{sign}{:02}:{:02}", seconds / HOUR, seconds / MINUTE % MINUTE)?;
        if seconds % MINUTE == 0 { Ok(()) } else { write!(f, ":{:02}", seconds % MINUTE) }
    }
}

impl fmt::Display for FixedOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl Offset for FixedOffset {
    fn fix(&self) -> FixedOffset {
        *self
    }
}

impl TimeZone for FixedOffset {
    type Offset = FixedOffset;

    fn from_offset(offset: &FixedOffset) -> Self {
        *offset
    }

    fn offset_from_local_datetime(&self, _local: &NaiveDateTime) -> LocalResult<FixedOffset> {
        LocalResult::Single(*self)
    }

    fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> FixedOffset {
        *self
    }
}

/// The zone of UTC, and its offset, which is none.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Utc;

impl fmt::Debug for Utc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Z")
    }
}

impl fmt::Display for Utc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UTC")
    }
}

impl Offset for Utc {
    fn fix(&self) -> FixedOffset {
        FixedOffset { local_minus_utc: 0 }
    }
}

impl TimeZone for Utc {
    type Offset = Utc;

    fn from_offset(_offset: &Utc) -> Self {
        Utc
    }

    fn offset_from_local_datetime(&self, _local: &NaiveDateTime) -> LocalResult<Utc> {
        LocalResult::Single(Utc)
    }

    fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> Utc {
        Utc
    }
}
