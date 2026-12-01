//! An instant, read in a zone.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use super::{
    Days, FixedOffset, Months, NANOS_OF_SECOND, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    SECONDS_OF_DAY, TimeDelta, TimeZone, Timelike, Utc,
};

const MILLIS_OF_SECOND: i64 = 1_000;
const MICROS_OF_SECOND: i64 = 1_000_000;
const NANOS_OF_MILLI: i64 = 1_000_000;
const NANOS_OF_MICRO: i64 = 1_000;

/// An instant and the offset of the zone it is read in. Two of them are the same when their instant is, whatever
/// the zone of each.
#[derive(Clone)]
pub struct DateTime<Tz: TimeZone> {
    /// The date and time of the instant in UTC.
    datetime: NaiveDateTime,
    offset: Tz::Offset,
}

impl<Tz: TimeZone> Copy for DateTime<Tz> where Tz::Offset: Copy {}

impl<Tz: TimeZone> DateTime<Tz> {
    /// The instant of a date and time in UTC, with the offset of its zone at it.
    #[must_use]
    pub const fn from_naive_utc_and_offset(datetime: NaiveDateTime, offset: Tz::Offset) -> Self {
        Self { datetime, offset }
    }

    /// The date and time of the instant in UTC.
    #[must_use]
    pub const fn naive_utc(&self) -> NaiveDateTime {
        self.datetime
    }

    /// The date and time of the instant in its zone. Next to the first and the last date the local date may be a
    /// day past them, as the reference reads it: an instant there has a local time, never a panic.
    #[must_use]
    pub fn naive_local(&self) -> NaiveDateTime {
        self.datetime.overflowing_shifted(self.offset.fix().local_minus_utc())
    }

    /// The date of the instant in its zone.
    #[must_use]
    pub fn date_naive(&self) -> NaiveDate {
        self.naive_local().date()
    }

    /// The time of day of the instant in its zone.
    #[must_use]
    pub fn time(&self) -> NaiveTime {
        self.local().1
    }

    /// The day and the time of day the clocks of the zone show. Next to the first and the last date the day may
    /// be one no date has, and it still has a year and a day of the week.
    pub(super) fn local(&self) -> (super::date::Day, NaiveTime) {
        let (time, days) = self.datetime.time().shifted(self.offset.fix().local_minus_utc());
        (super::date::Day(i64::from(self.datetime.date().to_epoch_days()) + days), time)
    }

    /// The offset of the zone at the instant.
    #[must_use]
    pub const fn offset(&self) -> &Tz::Offset {
        &self.offset
    }

    /// The zone the instant is read in.
    #[must_use]
    pub fn timezone(&self) -> Tz {
        Tz::from_offset(&self.offset)
    }

    /// The same instant, read in another zone.
    #[must_use]
    pub fn with_timezone<Tz2: TimeZone>(&self, zone: &Tz2) -> DateTime<Tz2> {
        zone.from_utc_datetime(&self.datetime)
    }

    /// The same instant, read in UTC.
    #[must_use]
    pub const fn to_utc(&self) -> DateTime<Utc> {
        DateTime { datetime: self.datetime, offset: Utc }
    }

    /// The same instant, with the offset of its zone as a fixed one.
    #[must_use]
    pub fn fixed_offset(&self) -> DateTime<FixedOffset> {
        DateTime { datetime: self.datetime, offset: self.offset.fix() }
    }

    /// The whole seconds from 1970 to the instant: a leap second counts as the second before it.
    #[must_use]
    pub fn timestamp(&self) -> i64 {
        i64::from(self.datetime.date().to_epoch_days()) * SECONDS_OF_DAY
            + i64::from(self.datetime.time().num_seconds_from_midnight())
    }

    /// The nanoseconds past the whole second, which during a leap second are a second or more.
    #[must_use]
    pub fn timestamp_subsec_nanos(&self) -> u32 {
        self.datetime.time().nanosecond()
    }

    /// The milliseconds past the whole second.
    #[must_use]
    pub fn timestamp_subsec_millis(&self) -> u32 {
        self.timestamp_subsec_nanos() / NANOS_OF_MILLI as u32
    }

    /// The microseconds past the whole second.
    #[must_use]
    pub fn timestamp_subsec_micros(&self) -> u32 {
        self.timestamp_subsec_nanos() / NANOS_OF_MICRO as u32
    }

    /// The whole milliseconds from 1970 to the instant.
    #[must_use]
    pub fn timestamp_millis(&self) -> i64 {
        self.timestamp() * MILLIS_OF_SECOND
            + i64::from(self.timestamp_subsec_nanos()) / NANOS_OF_MILLI
    }

    /// The whole microseconds from 1970 to the instant.
    #[must_use]
    pub fn timestamp_micros(&self) -> i64 {
        self.timestamp() * MICROS_OF_SECOND
            + i64::from(self.timestamp_subsec_nanos()) / NANOS_OF_MICRO
    }

    /// The nanoseconds from 1970 to the instant, when a 64-bit integer counts them: from 1677 to 2262.
    #[must_use]
    pub fn timestamp_nanos_opt(&self) -> Option<i64> {
        let (mut seconds, mut nanos) = (self.timestamp(), i64::from(self.timestamp_subsec_nanos()));
        // Before 1970 the seconds are counted down and the fraction up: counted from the second after, the first
        // nanoseconds a 64-bit integer holds do not overflow on the way.
        if seconds < 0 {
            seconds += 1;
            nanos -= i64::from(NANOS_OF_SECOND);
        }
        seconds.checked_mul(i64::from(NANOS_OF_SECOND))?.checked_add(nanos)
    }

    /// The instant a duration after this one, read in the same zone, when its date is within the bounds.
    #[must_use]
    pub fn checked_add_signed(&self, duration: TimeDelta) -> Option<Self> {
        let datetime = self.datetime.checked_add_signed(duration)?;
        Some(self.timezone().from_utc_datetime(&datetime))
    }

    /// The instant a duration before this one, read in the same zone, when its date is within the bounds.
    #[must_use]
    pub fn checked_sub_signed(&self, duration: TimeDelta) -> Option<Self> {
        let datetime = self.datetime.checked_sub_signed(duration)?;
        Some(self.timezone().from_utc_datetime(&datetime))
    }

    /// The instant whose local date and time in the zone is this one's after a change, when that local time is
    /// within the bounds and is one instant there.
    fn moved_local(
        &self,
        change: impl FnOnce(NaiveDateTime) -> Option<NaiveDateTime>,
    ) -> Option<Self> {
        let local = change(self.datetime.shifted(self.offset.fix().local_minus_utc())?)?;
        self.timezone().from_local_datetime(&local).single()
    }

    /// The same local time so many months later, when it is one instant of the zone.
    #[must_use]
    pub fn checked_add_months(&self, months: Months) -> Option<Self> {
        self.moved_local(|local| local.checked_add_months(months))
    }

    /// The same local time so many months earlier, when it is one instant of the zone.
    #[must_use]
    pub fn checked_sub_months(&self, months: Months) -> Option<Self> {
        self.moved_local(|local| local.checked_sub_months(months))
    }

    /// The same local time so many days later, when it is one instant of the zone.
    #[must_use]
    pub fn checked_add_days(&self, days: Days) -> Option<Self> {
        self.moved_local(|local| local.checked_add_days(days))
    }

    /// The same local time so many days earlier, when it is one instant of the zone.
    #[must_use]
    pub fn checked_sub_days(&self, days: Days) -> Option<Self> {
        self.moved_local(|local| local.checked_sub_days(days))
    }

    /// The duration from another instant to this one.
    #[must_use]
    pub fn signed_duration_since<Tz2: TimeZone>(&self, other: DateTime<Tz2>) -> TimeDelta {
        self.datetime.signed_duration_since(other.datetime)
    }

    /// The instant as the Internet writes it: its local date and time with a `T` between, and its offset in
    /// hours and minutes.
    #[must_use]
    pub fn to_rfc3339(&self) -> String {
        self.to_rfc3339_opts(super::SecondsFormat::AutoSi, false)
    }
}

impl DateTime<Utc> {
    /// The first instant of 1970.
    pub const UNIX_EPOCH: Self =
        Self { datetime: NaiveDateTime::new(NaiveDate::EPOCH, NaiveTime::MIN), offset: Utc };

    /// The instant so many seconds from 1970 and nanoseconds past them, when its date is within the bounds. The
    /// nanoseconds are a second or more only for a leap second.
    #[must_use]
    pub fn from_timestamp(seconds: i64, nanos: u32) -> Option<Self> {
        let days = i32::try_from(seconds.div_euclid(SECONDS_OF_DAY)).ok()?;
        let of_day = u32::try_from(seconds.rem_euclid(SECONDS_OF_DAY)).ok()?;
        let date = NaiveDate::from_epoch_days(days)?;
        let time = NaiveTime::from_num_seconds_from_midnight_opt(of_day, nanos)?;
        Some(Self { datetime: NaiveDateTime::new(date, time), offset: Utc })
    }

    /// The instant so many milliseconds from 1970, when its date is within the bounds.
    #[must_use]
    pub fn from_timestamp_millis(millis: i64) -> Option<Self> {
        let nanos = millis.rem_euclid(MILLIS_OF_SECOND) * NANOS_OF_MILLI;
        Self::from_timestamp(millis.div_euclid(MILLIS_OF_SECOND), u32::try_from(nanos).ok()?)
    }

    /// The instant so many microseconds from 1970, when its date is within the bounds.
    #[must_use]
    pub fn from_timestamp_micros(micros: i64) -> Option<Self> {
        let nanos = micros.rem_euclid(MICROS_OF_SECOND) * NANOS_OF_MICRO;
        Self::from_timestamp(micros.div_euclid(MICROS_OF_SECOND), u32::try_from(nanos).ok()?)
    }

    /// The instant so many nanoseconds from 1970: every count is within the bounds.
    #[must_use]
    pub fn from_timestamp_nanos(nanos: i64) -> Self {
        let second = i64::from(NANOS_OF_SECOND);
        // The quotient is within three centuries of 1970 and what is left is under a second.
        Self::from_timestamp(nanos.div_euclid(second), nanos.rem_euclid(second) as u32)
            .expect("timestamp in nanos is always in range")
    }
}

/// The parts of the time of day of the instant in its zone.
impl<Tz: TimeZone> Timelike for DateTime<Tz> {
    fn hour(&self) -> u32 {
        self.time().hour()
    }

    fn minute(&self) -> u32 {
        self.time().minute()
    }

    fn second(&self) -> u32 {
        self.time().second()
    }

    fn nanosecond(&self) -> u32 {
        self.time().nanosecond()
    }

    fn num_seconds_from_midnight(&self) -> u32 {
        self.time().num_seconds_from_midnight()
    }

    fn with_hour(&self, hour: u32) -> Option<Self> {
        self.map_local(|local| local.with_hour(hour))
    }

    fn with_minute(&self, minute: u32) -> Option<Self> {
        self.map_local(|local| local.with_minute(minute))
    }

    fn with_second(&self, second: u32) -> Option<Self> {
        self.map_local(|local| local.with_second(second))
    }

    fn with_nanosecond(&self, nanosecond: u32) -> Option<Self> {
        self.map_local(|local| local.with_nanosecond(nanosecond))
    }
}

impl<Tz: TimeZone> DateTime<Tz> {
    /// The instant whose local time is `change` of this one's, when the zone's clocks show that time once.
    fn map_local(
        &self,
        change: impl FnOnce(NaiveDateTime) -> Option<NaiveDateTime>,
    ) -> Option<Self> {
        let local = change(self.naive_local())?;
        self.timezone().from_local_datetime(&local).single()
    }
}

impl<Tz: TimeZone> std::ops::Add<TimeDelta> for DateTime<Tz> {
    type Output = Self;

    /// The instant a duration after this one.
    ///
    /// # Panics
    ///
    /// When the instant falls out of the dates there are.
    fn add(self, duration: TimeDelta) -> Self {
        self.checked_add_signed(duration).expect("`DateTime + TimeDelta` overflowed")
    }
}

impl<Tz: TimeZone> std::ops::Sub<TimeDelta> for DateTime<Tz> {
    type Output = Self;

    /// The instant a duration before this one.
    ///
    /// # Panics
    ///
    /// When the instant falls out of the dates there are.
    fn sub(self, duration: TimeDelta) -> Self {
        self.checked_sub_signed(duration).expect("`DateTime - TimeDelta` overflowed")
    }
}

impl Default for DateTime<Utc> {
    /// The first instant of 1970.
    fn default() -> Self {
        Self::UNIX_EPOCH
    }
}

impl<Tz: TimeZone, Tz2: TimeZone> PartialEq<DateTime<Tz2>> for DateTime<Tz> {
    fn eq(&self, other: &DateTime<Tz2>) -> bool {
        self.datetime == other.datetime
    }
}

impl<Tz: TimeZone> Eq for DateTime<Tz> {}

impl<Tz: TimeZone, Tz2: TimeZone> PartialOrd<DateTime<Tz2>> for DateTime<Tz> {
    fn partial_cmp(&self, other: &DateTime<Tz2>) -> Option<Ordering> {
        Some(self.datetime.cmp(&other.datetime))
    }
}

impl<Tz: TimeZone> Ord for DateTime<Tz> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.datetime.cmp(&other.datetime)
    }
}

impl<Tz: TimeZone> Hash for DateTime<Tz> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.datetime.hash(state);
    }
}

/// The local date and time and, right after, the offset.
impl<Tz: TimeZone> fmt::Debug for DateTime<Tz> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}{:?}", self.naive_local(), self.offset)
    }
}

/// The local date and time, a space and the offset.
impl<Tz: TimeZone> fmt::Display for DateTime<Tz>
where
    Tz::Offset: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.naive_local(), self.offset)
    }
}

/// The date of an instant is the one its zone's clocks show, also when that day is past the bounds of the dates.
impl<Tz: TimeZone> super::Datelike for DateTime<Tz> {
    fn year(&self) -> i32 {
        self.local().0.year()
    }

    fn month(&self) -> u32 {
        self.local().0.month()
    }

    fn day(&self) -> u32 {
        self.local().0.day()
    }

    fn ordinal(&self) -> u32 {
        self.local().0.ordinal()
    }

    fn weekday(&self) -> super::Weekday {
        self.local().0.weekday()
    }

    fn iso_week(&self) -> super::IsoWeek {
        self.local().0.iso_week()
    }

    fn with_year(&self, year: i32) -> Option<Self> {
        self.map_local(|local| super::Datelike::with_year(&local, year))
    }

    fn with_month(&self, month: u32) -> Option<Self> {
        self.map_local(|local| super::Datelike::with_month(&local, month))
    }

    fn with_day(&self, day: u32) -> Option<Self> {
        self.map_local(|local| super::Datelike::with_day(&local, day))
    }

    fn with_ordinal(&self, ordinal: u32) -> Option<Self> {
        self.map_local(|local| super::Datelike::with_ordinal(&local, ordinal))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::time::{
        DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Timelike,
    };

    fn local(
        date: (i32, u32, u32),
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
    ) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(date.0, date.1, date.2)
            .and_then(|day| day.and_hms_nano_opt(hour, minute, second, nano))
            .expect("a date and a time")
    }

    fn an_hour_east() -> DateTime<FixedOffset> {
        let zone = FixedOffset::east_opt(3_600).expect("an offset under a day");
        zone.from_local_datetime(&local((2024, 3, 15), 10, 20, 30, 0))
            .single()
            .expect("one instant")
    }

    fn local_of(instant: Option<DateTime<FixedOffset>>) -> Option<NaiveDateTime> {
        instant.map(|instant| instant.naive_local())
    }

    #[test]
    fn an_instant_changes_one_field_of_its_local_time() {
        let instant = an_hour_east();
        assert_eq!(local_of(instant.with_minute(5)), Some(local((2024, 3, 15), 10, 5, 30, 0)));
        assert_eq!(local_of(instant.with_second(7)), Some(local((2024, 3, 15), 10, 20, 7, 0)));
        assert_eq!(local_of(instant.with_nanosecond(9)), Some(local((2024, 3, 15), 10, 20, 30, 9)));
        assert_eq!(local_of(instant.with_minute(60)), None);
    }

    #[test]
    fn an_instant_changes_the_year_or_the_day_of_the_year_of_its_local_date() {
        let instant = an_hour_east();
        assert_eq!(local_of(instant.with_year(2023)), Some(local((2023, 3, 15), 10, 20, 30, 0)));
        assert_eq!(local_of(instant.with_ordinal(1)), Some(local((2024, 1, 1), 10, 20, 30, 0)));
        assert_eq!(local_of(instant.with_ordinal(367)), None);
        assert_eq!(
            instant.with_year(2023).map(|changed| changed.offset().local_minus_utc()),
            Some(3_600)
        );
    }
}
