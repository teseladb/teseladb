//! The fields a text gave, and the date, the time or the instant they fix.

use teseladb_tz::civil::{days_from_civil, iso_week_one, leap};

use super::ParseError;
use crate::time::{
    DateTime, Datelike, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    TimeDelta, TimeZone, Timelike, Weekday,
};

const NANOSECONDS_OF_SECOND: u32 = 1_000_000_000;
const DAYS_OF_WEEK: i64 = 7;
/// A year of two digits under this one is of the century of 2000, and from it on of the century of 1900.
const PIVOT_YEAR: i32 = 70;

/// The fields read from a text. Each may be missing, and a field read twice must have one value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Parsed {
    year: Option<i32>,
    year_div_100: Option<i32>,
    year_mod_100: Option<i32>,
    isoyear: Option<i32>,
    isoyear_mod_100: Option<i32>,
    quarter: Option<u32>,
    month: Option<u32>,
    week_from_sun: Option<u32>,
    week_from_mon: Option<u32>,
    isoweek: Option<u32>,
    weekday: Option<Weekday>,
    ordinal: Option<u32>,
    day: Option<u32>,
    /// 0 for the morning and 1 for the afternoon.
    hour_div_12: Option<u32>,
    hour_mod_12: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    nanosecond: Option<u32>,
    timestamp: Option<i64>,
    offset: Option<i32>,
}

/// Keeps a value in its field, unless the field already has another.
fn keep<T: PartialEq>(field: &mut Option<T>, value: T) -> Result<(), ParseError> {
    match field {
        Some(kept) if *kept != value => Err(ParseError::Impossible),
        _ => {
            *field = Some(value);
            Ok(())
        }
    }
}

/// Keeps a value that is within the bounds of its field.
fn keep_within(
    field: &mut Option<u32>,
    value: i64,
    least: i64,
    most: i64,
) -> Result<(), ParseError> {
    if value < least || value > most {
        return Err(ParseError::OutOfRange);
    }
    keep(field, value as u32)
}

fn whole(value: i64) -> Result<i32, ParseError> {
    i32::try_from(value).map_err(|_| ParseError::OutOfRange)
}

fn two_digits(value: i64) -> Result<i32, ParseError> {
    if (0..100).contains(&value) { Ok(value as i32) } else { Err(ParseError::OutOfRange) }
}

impl Parsed {
    /// No field yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn set_year(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.year, whole(value)?)
    }

    pub(super) fn set_year_div_100(&mut self, value: i64) -> Result<(), ParseError> {
        if value < 0 {
            return Err(ParseError::OutOfRange);
        }
        keep(&mut self.year_div_100, whole(value)?)
    }

    pub(super) fn set_year_mod_100(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.year_mod_100, two_digits(value)?)
    }

    pub(super) fn set_isoyear(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.isoyear, whole(value)?)
    }

    pub(super) fn set_isoyear_mod_100(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.isoyear_mod_100, two_digits(value)?)
    }

    pub(super) fn set_quarter(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.quarter, value, 1, 4)
    }

    pub(super) fn set_month(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.month, value, 1, 12)
    }

    pub(super) fn set_week_from_sun(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.week_from_sun, value, 0, 53)
    }

    pub(super) fn set_week_from_mon(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.week_from_mon, value, 0, 53)
    }

    pub(super) fn set_isoweek(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.isoweek, value, 1, 53)
    }

    pub(super) fn set_weekday(&mut self, value: Weekday) -> Result<(), ParseError> {
        keep(&mut self.weekday, value)
    }

    pub(super) fn set_ordinal(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.ordinal, value, 1, 366)
    }

    pub(super) fn set_day(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.day, value, 1, 31)
    }

    pub(super) fn set_ampm(&mut self, afternoon: bool) -> Result<(), ParseError> {
        keep(&mut self.hour_div_12, u32::from(afternoon))
    }

    /// An hour of a clock of twelve: its 12 is the hour 0 of its half of the day.
    pub(super) fn set_hour12(&mut self, value: i64) -> Result<(), ParseError> {
        if !(1..=12).contains(&value) {
            return Err(ParseError::OutOfRange);
        }
        keep(&mut self.hour_mod_12, (value % 12) as u32)
    }

    pub(super) fn set_hour(&mut self, value: i64) -> Result<(), ParseError> {
        if !(0..24).contains(&value) {
            return Err(ParseError::OutOfRange);
        }
        keep(&mut self.hour_div_12, (value / 12) as u32)?;
        keep(&mut self.hour_mod_12, (value % 12) as u32)
    }

    pub(super) fn set_minute(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.minute, value, 0, 59)
    }

    pub(super) fn set_second(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.second, value, 0, 60)
    }

    pub(super) fn set_nanosecond(&mut self, value: i64) -> Result<(), ParseError> {
        keep_within(&mut self.nanosecond, value, 0, i64::from(NANOSECONDS_OF_SECOND) - 1)
    }

    pub(super) fn set_timestamp(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.timestamp, value)
    }

    pub(super) fn set_offset(&mut self, value: i64) -> Result<(), ParseError> {
        keep(&mut self.offset, whole(value)?)
    }
}

/// The year its three fields give: the whole year, its hundreds and its last two digits.
fn year_of(
    year: Option<i32>,
    hundreds: Option<i32>,
    last_two: Option<i32>,
) -> Result<Option<i32>, ParseError> {
    match (year, hundreds, last_two) {
        (year, None, None) => Ok(year),
        // The parts of a year are those of a year that is not negative, and must be its own.
        (Some(year), hundreds, last_two) => {
            let same = year >= 0
                && hundreds.is_none_or(|hundreds| hundreds == year / 100)
                && last_two.is_none_or(|last_two| last_two == year % 100);
            if same { Ok(Some(year)) } else { Err(ParseError::Impossible) }
        }
        (None, Some(hundreds), Some(last_two)) => {
            let year = hundreds.checked_mul(100).and_then(|year| year.checked_add(last_two));
            Ok(Some(year.ok_or(ParseError::OutOfRange)?))
        }
        (None, None, Some(last_two)) => {
            Ok(Some(last_two + if last_two < PIVOT_YEAR { 2000 } else { 1900 }))
        }
        (None, Some(_), None) => Err(ParseError::NotEnough),
    }
}

/// The days of a year.
fn days_of(year: i32) -> u32 {
    if leap(i64::from(year)) { 366 } else { 365 }
}

/// The date of a day of a year, when the year has that day and the date is within the bounds.
fn day_of_year(year: i32, ordinal: i64) -> Option<NaiveDate> {
    if ordinal < 1 || ordinal > i64::from(days_of(year)) {
        return None;
    }
    let day = days_from_civil(i64::from(year), 1, 1) + ordinal - 1;
    NaiveDate::from_epoch_days(i32::try_from(day).ok()?)
}

/// The date of a day of an ISO week of a year, when the year has that week and the date is within the bounds.
fn day_of_iso_week(year: i32, week: u32, weekday: Weekday) -> Option<NaiveDate> {
    let first = iso_week_one(i64::from(year));
    let weeks = (iso_week_one(i64::from(year) + 1) - first) / DAYS_OF_WEEK;
    if week < 1 || i64::from(week) > weeks {
        return None;
    }
    let day =
        first + (i64::from(week) - 1) * DAYS_OF_WEEK + i64::from(weekday.num_days_from_monday());
    NaiveDate::from_epoch_days(i32::try_from(day).ok()?)
}

/// The date of a day of a week counted from the first `start` day of the year: the days before it are of week 0.
fn day_of_week_from(
    year: i32,
    week: u32,
    weekday: Weekday,
    start: Weekday,
) -> Result<NaiveDate, ParseError> {
    let first = day_of_year(year, 1).ok_or(ParseError::OutOfRange)?;
    let first_week = 1 + i64::from(start.days_since(first.weekday()));
    let ordinal =
        first_week + (i64::from(week) - 1) * DAYS_OF_WEEK + i64::from(weekday.days_since(start));
    day_of_year(year, ordinal).ok_or(ParseError::Impossible)
}

/// The week of a date counted from the first `start` day of its year.
pub(super) fn weeks_from(date: &impl Datelike, start: Weekday) -> i32 {
    (date.ordinal() as i32 - date.weekday().days_since(start) as i32 + 6) / 7
}

impl Parsed {
    /// Whether a date has the year, the month and the day that were read.
    fn has_year_month_day(&self, date: NaiveDate) -> bool {
        let year = date.year();
        // A negative year has no hundreds and no last two digits to be read.
        let (hundreds, last_two) =
            if year >= 0 { (Some(year / 100), Some(year % 100)) } else { (None, None) };
        self.year.is_none_or(|read| read == year)
            && self.year_div_100.or(hundreds) == hundreds
            && self.year_mod_100.or(last_two) == last_two
            && self.month.is_none_or(|read| read == date.month())
            && self.day.is_none_or(|read| read == date.day())
    }

    /// Whether a date has the ISO year, the ISO week and the day of the week that were read.
    fn has_iso_week(&self, date: NaiveDate) -> bool {
        let week = date.iso_week();
        let last_two = (week.year() >= 0).then(|| week.year() % 100);
        self.isoyear.is_none_or(|read| read == week.year())
            && self.isoyear_mod_100.or(last_two) == last_two
            && self.isoweek.is_none_or(|read| read == week.week())
            && self.weekday.is_none_or(|read| read == date.weekday())
    }

    /// Whether a date has the day of the year and the weeks from Sunday and from Monday that were read.
    fn has_ordinal(&self, date: NaiveDate) -> bool {
        self.ordinal.is_none_or(|read| read == date.ordinal())
            && self.week_from_sun.is_none_or(|read| read as i32 == weeks_from(&date, Weekday::Sun))
            && self.week_from_mon.is_none_or(|read| read as i32 == weeks_from(&date, Weekday::Mon))
    }

    /// The date the fields fix: by its year with its month and day, with its day of the year or with a week and
    /// a day of the week, or by its ISO year, week and day. Every other field read must agree with it.
    ///
    /// # Errors
    ///
    /// `NotEnough` when the fields fix no date, `Impossible` when they disagree and `OutOfRange` when the
    /// calendar does not have the date.
    pub fn to_naive_date(&self) -> Result<NaiveDate, ParseError> {
        let year = year_of(self.year, self.year_div_100, self.year_mod_100)?;
        let isoyear = year_of(self.isoyear, None, self.isoyear_mod_100)?;
        let (agrees, date) = match (year, isoyear, self) {
            (Some(year), _, Self { month: Some(month), day: Some(day), .. }) => {
                let date =
                    NaiveDate::from_ymd_opt(year, *month, *day).ok_or(ParseError::OutOfRange)?;
                (self.has_iso_week(date) && self.has_ordinal(date), date)
            }
            (Some(year), _, Self { ordinal: Some(ordinal), .. }) => {
                let date = day_of_year(year, i64::from(*ordinal)).ok_or(ParseError::OutOfRange)?;
                (
                    self.has_year_month_day(date)
                        && self.has_iso_week(date)
                        && self.has_ordinal(date),
                    date,
                )
            }
            (Some(year), _, Self { week_from_sun: Some(week), weekday: Some(weekday), .. }) => {
                let date = day_of_week_from(year, *week, *weekday, Weekday::Sun)?;
                (
                    self.has_year_month_day(date)
                        && self.has_iso_week(date)
                        && self.has_ordinal(date),
                    date,
                )
            }
            (Some(year), _, Self { week_from_mon: Some(week), weekday: Some(weekday), .. }) => {
                let date = day_of_week_from(year, *week, *weekday, Weekday::Mon)?;
                (
                    self.has_year_month_day(date)
                        && self.has_iso_week(date)
                        && self.has_ordinal(date),
                    date,
                )
            }
            (_, Some(isoyear), Self { isoweek: Some(week), weekday: Some(weekday), .. }) => {
                let date =
                    day_of_iso_week(isoyear, *week, *weekday).ok_or(ParseError::OutOfRange)?;
                (self.has_year_month_day(date) && self.has_ordinal(date), date)
            }
            _ => return Err(ParseError::NotEnough),
        };
        if agrees && self.quarter.is_none_or(|quarter| quarter == date.quarter()) {
            Ok(date)
        } else {
            Err(ParseError::Impossible)
        }
    }

    /// The time of day the fields fix: an hour, with its half of the day when it is of a clock of twelve, and a
    /// minute. The second may be missing; a fraction needs its second.
    ///
    /// # Errors
    ///
    /// `NotEnough` when the hour, its half of the day or the minute is missing, or a fraction has no second.
    pub fn to_naive_time(&self) -> Result<NaiveTime, ParseError> {
        let (Some(half), Some(hour), Some(minute)) =
            (self.hour_div_12, self.hour_mod_12, self.minute)
        else {
            return Err(ParseError::NotEnough);
        };
        // A second 60 is the last second of its minute with a second more of nanoseconds.
        let (second, leap) = match self.second.unwrap_or(0) {
            60 => (59, NANOSECONDS_OF_SECOND),
            second => (second, 0),
        };
        if self.nanosecond.is_some() && self.second.is_none() {
            return Err(ParseError::NotEnough);
        }
        NaiveTime::from_hms_nano_opt(
            half * 12 + hour,
            minute,
            second,
            leap + self.nanosecond.unwrap_or(0),
        )
        .ok_or(ParseError::OutOfRange)
    }
}

impl Parsed {
    /// The date and time the fields fix, where `offset` is what the local time is ahead of UTC: the seconds that
    /// tell a count of seconds from 1970 apart from the local date and time. With that count and without a
    /// whole date and time, the count gives the fields that are missing.
    ///
    /// # Errors
    ///
    /// As [`Self::to_naive_date`] and [`Self::to_naive_time`], and `Impossible` when the count of seconds is not
    /// that of the date and time.
    pub fn to_naive_datetime_with_offset(&self, offset: i32) -> Result<NaiveDateTime, ParseError> {
        match (self.to_naive_date(), self.to_naive_time(), self.timestamp) {
            (Ok(date), Ok(time), given) => {
                let datetime = date.and_time(time);
                let timestamp = datetime.and_utc().timestamp() - i64::from(offset);
                // In a leap second the count may be that of the second after it.
                let leap = datetime.nanosecond() >= NANOSECONDS_OF_SECOND;
                match given {
                    Some(given) if given != timestamp && !(leap && given == timestamp + 1) => {
                        Err(ParseError::Impossible)
                    }
                    _ => Ok(datetime),
                }
            }
            (date, time, Some(timestamp)) => {
                // A field that is wrong stays wrong; only what is missing can come from the count.
                for wrong in [ParseError::OutOfRange, ParseError::Impossible] {
                    if date == Err(wrong) || time == Err(wrong) {
                        return Err(wrong);
                    }
                }
                let local =
                    timestamp.checked_add(i64::from(offset)).ok_or(ParseError::OutOfRange)?;
                let mut datetime =
                    DateTime::from_timestamp(local, 0).ok_or(ParseError::OutOfRange)?.naive_utc();
                let mut filled = self.clone();
                if filled.second == Some(60) {
                    // The count has no leap second: it is of the second 59, or of the second after the leap one.
                    match datetime.second() {
                        59 => {}
                        0 => {
                            datetime = datetime
                                .checked_sub_signed(TimeDelta::seconds(1))
                                .ok_or(ParseError::OutOfRange)?;
                        }
                        _ => return Err(ParseError::Impossible),
                    }
                } else {
                    filled.set_second(i64::from(datetime.second()))?;
                }
                filled.set_year(i64::from(datetime.year()))?;
                filled.set_ordinal(i64::from(datetime.ordinal()))?;
                filled.set_hour(i64::from(datetime.hour()))?;
                filled.set_minute(i64::from(datetime.minute()))?;
                Ok(filled.to_naive_date()?.and_time(filled.to_naive_time()?))
            }
            (date, time, None) => Ok(date?.and_time(time?)),
        }
    }

    /// The instant the fields fix with the offset that was read, or in UTC when a count of seconds from 1970
    /// was read without one.
    ///
    /// # Errors
    ///
    /// As [`Self::to_naive_datetime_with_offset`], and `NotEnough` without an offset and without a count.
    pub fn to_datetime(&self) -> Result<DateTime<FixedOffset>, ParseError> {
        let offset = match (self.offset, self.timestamp) {
            (Some(offset), _) => offset,
            (None, Some(_)) => 0,
            (None, None) => return Err(ParseError::NotEnough),
        };
        let datetime = self.to_naive_datetime_with_offset(offset)?;
        let zone = FixedOffset::east_opt(offset).ok_or(ParseError::OutOfRange)?;
        // A fixed offset gives every local time one instant, or none when that instant is out of the dates.
        zone.from_local_datetime(&datetime).single().ok_or(ParseError::Impossible)
    }

    /// The instant the fields fix as a local time of a zone. An offset that was read must be the one the zone
    /// has then, and it chooses between the two instants of a local time the zone's clocks showed twice.
    ///
    /// # Errors
    ///
    /// As [`Self::to_naive_datetime_with_offset`]; `Impossible` when the zone has no such local time or
    /// another offset, and `NotEnough` when it has the local time twice and nothing chooses.
    pub fn to_datetime_with_timezone<Tz: TimeZone>(
        &self,
        zone: &Tz,
    ) -> Result<DateTime<Tz>, ParseError> {
        // A count of seconds is an instant, and the zone says what its offset is then.
        let offset = match self.timestamp {
            Some(timestamp) => {
                let utc = DateTime::from_timestamp(timestamp, self.nanosecond.unwrap_or(0))
                    .ok_or(ParseError::OutOfRange)?
                    .naive_utc();
                zone.offset_from_utc_datetime(&utc).fix().local_minus_utc()
            }
            None => 0,
        };
        let has_offset_read = |instant: &DateTime<Tz>| {
            self.offset.is_none_or(|offset| instant.offset().fix().local_minus_utc() == offset)
        };
        let datetime = self.to_naive_datetime_with_offset(offset)?;
        match zone.from_local_datetime(&datetime) {
            LocalResult::None => Err(ParseError::Impossible),
            LocalResult::Single(instant) if has_offset_read(&instant) => Ok(instant),
            LocalResult::Single(_) => Err(ParseError::Impossible),
            LocalResult::Ambiguous(first, second) => {
                match (has_offset_read(&first), has_offset_read(&second)) {
                    (true, false) => Ok(first),
                    (false, true) => Ok(second),
                    (false, false) => Err(ParseError::Impossible),
                    (true, true) => Err(ParseError::NotEnough),
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{
        Datelike, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset,
        ParseError, Parsed, TimeZone, Timelike, Weekday,
    };

    const HOUR: i32 = 3_600;
    const LAST_YEAR: i64 = 262_142;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a date of the calendar")
    }

    fn at(date: NaiveDate, hour: u32, minute: u32, second: u32) -> NaiveDateTime {
        date.and_hms_opt(hour, minute, second).expect("a time of the day")
    }

    fn leap_second_of(date: NaiveDate) -> NaiveDateTime {
        date.and_hms_nano_opt(23, 59, 59, 1_000_000_000).expect("the leap second of the day")
    }

    fn east(seconds: i32) -> FixedOffset {
        FixedOffset::east_opt(seconds).expect("an offset under a day")
    }

    /// The fields of a year, a month and a day.
    fn ymd(year: i64, month: i64, day: i64) -> Parsed {
        let mut parsed = Parsed::new();
        parsed.set_year(year).expect("a year");
        parsed.set_month(month).expect("a month");
        parsed.set_day(day).expect("a day");
        parsed
    }

    /// The fields of a year, a month, a day, an hour and a minute.
    fn ymd_hm(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> Parsed {
        let mut parsed = ymd(year, month, day);
        parsed.set_hour(hour).expect("an hour");
        parsed.set_minute(minute).expect("a minute");
        parsed
    }

    /// The fields of a count of seconds from 1970 alone.
    fn count(seconds: i64) -> Parsed {
        let mut parsed = Parsed::new();
        parsed.set_timestamp(seconds).expect("a count of seconds");
        parsed
    }

    /// A zone an hour east of UTC whose clocks skip the local hour 2 and show the local hour 3 twice, the second
    /// time at UTC.
    #[derive(Clone, Copy, Debug)]
    struct SkippingZone;

    impl TimeZone for SkippingZone {
        type Offset = FixedOffset;

        fn from_offset(_offset: &FixedOffset) -> Self {
            Self
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            match local.hour() {
                2 => LocalResult::None,
                3 => LocalResult::Ambiguous(east(HOUR), east(0)),
                _ => LocalResult::Single(east(HOUR)),
            }
        }

        fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> FixedOffset {
            east(HOUR)
        }
    }

    #[test]
    fn a_field_read_twice_keeps_one_value_and_refuses_another() {
        let mut parsed = Parsed::new();
        assert_eq!(parsed.set_month(3), Ok(()));
        assert_eq!(parsed.set_month(3), Ok(()));
        assert_eq!(parsed.set_month(4), Err(ParseError::Impossible));
        assert_eq!(parsed.set_hour(13), Ok(()));
        assert_eq!(parsed.set_ampm(false), Err(ParseError::Impossible));
        assert_eq!(parsed.set_hour12(1), Ok(()));
        assert_eq!(parsed.set_hour12(2), Err(ParseError::Impossible));
    }

    #[test]
    fn a_field_out_of_its_bounds_is_refused() {
        let mut parsed = Parsed::new();
        assert_eq!(parsed.set_year(i64::MAX), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_year_div_100(-1), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_year_mod_100(100), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_year_mod_100(-1), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_isoyear(i64::MIN), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_isoyear_mod_100(100), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_quarter(5), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_month(0), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_week_from_sun(54), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_week_from_mon(-1), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_isoweek(0), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_ordinal(367), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_day(32), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_hour12(0), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_hour12(13), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_hour(24), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_hour(-1), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_minute(60), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_second(61), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_nanosecond(1_000_000_000), Err(ParseError::OutOfRange));
        assert_eq!(parsed.set_offset(i64::MAX), Err(ParseError::OutOfRange));
        assert_eq!(parsed, Parsed::new());
    }

    #[test]
    fn a_year_and_its_parts_must_be_the_same_year() {
        let mut agreeing = ymd(2024, 3, 15);
        agreeing.set_year_div_100(20).expect("hundreds");
        agreeing.set_year_mod_100(24).expect("last two digits");
        assert_eq!(agreeing.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut other_hundreds = ymd(2024, 3, 15);
        other_hundreds.set_year_div_100(19).expect("hundreds");
        assert_eq!(other_hundreds.to_naive_date(), Err(ParseError::Impossible));

        let mut other_last_two = ymd(2024, 3, 15);
        other_last_two.set_year_mod_100(23).expect("last two digits");
        assert_eq!(other_last_two.to_naive_date(), Err(ParseError::Impossible));

        let mut negative = Parsed::new();
        negative.set_year(-5).expect("a year");
        negative.set_year_mod_100(5).expect("last two digits");
        negative.set_ordinal(1).expect("a day of the year");
        assert_eq!(negative.to_naive_date(), Err(ParseError::Impossible));
    }

    #[test]
    fn a_year_of_hundreds_and_two_digits_or_of_two_digits_alone() {
        let mut parts = Parsed::new();
        parts.set_year_div_100(19).expect("hundreds");
        parts.set_year_mod_100(99).expect("last two digits");
        parts.set_ordinal(1).expect("a day of the year");
        assert_eq!(parts.to_naive_date(), Ok(date(1999, 1, 1)));

        let mut too_many_hundreds = parts;
        too_many_hundreds.year_div_100 = Some(i32::MAX);
        assert_eq!(too_many_hundreds.to_naive_date(), Err(ParseError::OutOfRange));

        let mut before_pivot = Parsed::new();
        before_pivot.set_year_mod_100(69).expect("last two digits");
        before_pivot.set_ordinal(1).expect("a day of the year");
        assert_eq!(before_pivot.to_naive_date(), Ok(date(2069, 1, 1)));

        let mut at_pivot = Parsed::new();
        at_pivot.set_year_mod_100(70).expect("last two digits");
        at_pivot.set_ordinal(1).expect("a day of the year");
        assert_eq!(at_pivot.to_naive_date(), Ok(date(1970, 1, 1)));

        let mut hundreds_alone = Parsed::new();
        hundreds_alone.set_year_div_100(20).expect("hundreds");
        hundreds_alone.set_ordinal(1).expect("a day of the year");
        assert_eq!(hundreds_alone.to_naive_date(), Err(ParseError::NotEnough));
    }

    #[test]
    fn a_date_of_a_day_of_the_year() {
        let mut leap_year = Parsed::new();
        leap_year.set_year(2024).expect("a year");
        leap_year.set_ordinal(75).expect("a day of the year");
        assert_eq!(leap_year.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut other_month = leap_year;
        other_month.set_month(4).expect("a month");
        assert_eq!(other_month.to_naive_date(), Err(ParseError::Impossible));

        let mut last_of_common_year = Parsed::new();
        last_of_common_year.set_year(2023).expect("a year");
        last_of_common_year.set_ordinal(366).expect("a day of the year");
        assert_eq!(last_of_common_year.to_naive_date(), Err(ParseError::OutOfRange));

        let mut past_the_dates = Parsed::new();
        past_the_dates.set_year(LAST_YEAR + 1).expect("a year");
        past_the_dates.set_ordinal(1).expect("a day of the year");
        assert_eq!(past_the_dates.to_naive_date(), Err(ParseError::OutOfRange));

        let mut negative = Parsed::new();
        negative.set_year(-5).expect("a year");
        negative.set_ordinal(1).expect("a day of the year");
        assert_eq!(negative.to_naive_date(), Ok(date(-5, 1, 1)));
    }

    #[test]
    fn a_date_of_a_week_counted_from_sunday_or_from_monday() {
        // The first Sunday of 2024 is the 7th of January, and the first Monday its 1st.
        let mut from_sunday = Parsed::new();
        from_sunday.set_year(2024).expect("a year");
        from_sunday.set_week_from_sun(10).expect("a week");
        from_sunday.set_weekday(Weekday::Fri).expect("a day of the week");
        assert_eq!(from_sunday.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut from_monday = Parsed::new();
        from_monday.set_year(2024).expect("a year");
        from_monday.set_week_from_mon(11).expect("a week");
        from_monday.set_weekday(Weekday::Fri).expect("a day of the week");
        assert_eq!(from_monday.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut week_zero = Parsed::new();
        week_zero.set_year(2024).expect("a year");
        week_zero.set_week_from_sun(0).expect("a week");
        week_zero.set_weekday(Weekday::Mon).expect("a day of the week");
        assert_eq!(week_zero.to_naive_date(), Ok(date(2024, 1, 1)));

        // 2023 starts on a Sunday: its week 0 has no Saturday.
        let mut before_the_year = Parsed::new();
        before_the_year.set_year(2023).expect("a year");
        before_the_year.set_week_from_sun(0).expect("a week");
        before_the_year.set_weekday(Weekday::Sat).expect("a day of the week");
        assert_eq!(before_the_year.to_naive_date(), Err(ParseError::Impossible));

        let mut other_day = from_monday;
        other_day.set_day(16).expect("a day");
        assert_eq!(other_day.to_naive_date(), Err(ParseError::Impossible));

        let mut past_the_dates = Parsed::new();
        past_the_dates.set_year(LAST_YEAR + 1).expect("a year");
        past_the_dates.set_week_from_mon(1).expect("a week");
        past_the_dates.set_weekday(Weekday::Mon).expect("a day of the week");
        assert_eq!(past_the_dates.to_naive_date(), Err(ParseError::OutOfRange));
    }

    #[test]
    fn a_date_of_an_iso_week() {
        let mut full_year = Parsed::new();
        full_year.set_isoyear(2024).expect("an ISO year");
        full_year.set_isoweek(11).expect("an ISO week");
        full_year.set_weekday(Weekday::Fri).expect("a day of the week");
        assert_eq!(full_year.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut two_digits = Parsed::new();
        two_digits.set_isoyear_mod_100(24).expect("an ISO year of two digits");
        two_digits.set_isoweek(11).expect("an ISO week");
        two_digits.set_weekday(Weekday::Fri).expect("a day of the week");
        assert_eq!(two_digits.to_naive_date(), Ok(date(2024, 3, 15)));

        let mut other_year = full_year.clone();
        other_year.set_year(2023).expect("a year");
        assert_eq!(other_year.to_naive_date(), Err(ParseError::Impossible));

        let mut other_year_parts = full_year.clone();
        other_year_parts.set_year_div_100(20).expect("hundreds");
        other_year_parts.set_year_mod_100(23).expect("last two digits");
        assert_eq!(other_year_parts.to_naive_date(), Err(ParseError::Impossible));

        let mut other_month = full_year.clone();
        other_month.set_month(4).expect("a month");
        assert_eq!(other_month.to_naive_date(), Err(ParseError::Impossible));

        let mut other_ordinal = full_year;
        other_ordinal.set_ordinal(76).expect("a day of the year");
        assert_eq!(other_ordinal.to_naive_date(), Err(ParseError::Impossible));

        // 2021 has 52 ISO weeks.
        let mut week_53 = Parsed::new();
        week_53.set_isoyear(2021).expect("an ISO year");
        week_53.set_isoweek(53).expect("an ISO week");
        week_53.set_weekday(Weekday::Mon).expect("a day of the week");
        assert_eq!(week_53.to_naive_date(), Err(ParseError::OutOfRange));
    }

    #[test]
    fn every_other_field_must_agree_with_the_date() {
        let day = date(2024, 3, 15);
        let mut all = ymd(2024, 3, 15);
        all.set_isoyear(2024).expect("an ISO year");
        all.set_isoyear_mod_100(24).expect("an ISO year of two digits");
        all.set_isoweek(11).expect("an ISO week");
        all.set_weekday(Weekday::Fri).expect("a day of the week");
        all.set_ordinal(i64::from(day.ordinal())).expect("a day of the year");
        all.set_week_from_sun(10).expect("a week from Sunday");
        all.set_week_from_mon(11).expect("a week from Monday");
        all.set_quarter(1).expect("a quarter");
        assert_eq!(all.to_naive_date(), Ok(day));

        let disagreeing: [fn(&mut Parsed); 8] = [
            |parsed| parsed.isoyear = Some(2023),
            |parsed| parsed.isoyear_mod_100 = Some(23),
            |parsed| parsed.isoweek = Some(12),
            |parsed| parsed.weekday = Some(Weekday::Thu),
            |parsed| parsed.ordinal = Some(76),
            |parsed| parsed.week_from_sun = Some(11),
            |parsed| parsed.week_from_mon = Some(10),
            |parsed| parsed.quarter = Some(2),
        ];
        for change in disagreeing {
            let mut parsed = all.clone();
            change(&mut parsed);
            assert_eq!(parsed.to_naive_date(), Err(ParseError::Impossible), "{parsed:?}");
        }

        assert_eq!(ymd(2023, 2, 29).to_naive_date(), Err(ParseError::OutOfRange));
        assert_eq!(Parsed::new().to_naive_date(), Err(ParseError::NotEnough));
    }

    #[test]
    fn a_time_needs_its_hour_half_of_the_day_and_minute() {
        let mut hour_alone = Parsed::new();
        hour_alone.set_hour(10).expect("an hour");
        assert_eq!(hour_alone.to_naive_time(), Err(ParseError::NotEnough));

        let mut no_half = Parsed::new();
        no_half.set_hour12(12).expect("an hour of twelve");
        no_half.set_minute(30).expect("a minute");
        assert_eq!(no_half.to_naive_time(), Err(ParseError::NotEnough));

        let mut midnight = no_half.clone();
        midnight.set_ampm(false).expect("the morning");
        assert_eq!(
            midnight.to_naive_time(),
            NaiveTime::from_hms_opt(0, 30, 0).ok_or(ParseError::Invalid)
        );

        let mut noon = no_half;
        noon.set_ampm(true).expect("the afternoon");
        assert_eq!(
            noon.to_naive_time(),
            NaiveTime::from_hms_opt(12, 30, 0).ok_or(ParseError::Invalid)
        );

        let mut fraction_alone = hour_alone.clone();
        fraction_alone.set_minute(0).expect("a minute");
        fraction_alone.set_nanosecond(5).expect("a fraction");
        assert_eq!(fraction_alone.to_naive_time(), Err(ParseError::NotEnough));

        let mut fraction = fraction_alone;
        fraction.set_second(7).expect("a second");
        assert_eq!(
            fraction.to_naive_time(),
            NaiveTime::from_hms_nano_opt(10, 0, 7, 5).ok_or(ParseError::Invalid)
        );

        let mut leap = Parsed::new();
        leap.set_hour(23).expect("an hour");
        leap.set_minute(59).expect("a minute");
        leap.set_second(60).expect("the leap second");
        assert_eq!(
            leap.to_naive_time(),
            NaiveTime::from_hms_nano_opt(23, 59, 59, 1_000_000_000).ok_or(ParseError::Invalid)
        );
    }

    #[test]
    fn a_count_of_seconds_must_be_that_of_the_date_and_time() {
        let mut matching = ymd_hm(1970, 1, 2, 1, 0);
        matching.set_timestamp(86_400).expect("a count of seconds");
        assert_eq!(matching.to_naive_datetime_with_offset(HOUR), Ok(at(date(1970, 1, 2), 1, 0, 0)));
        assert_eq!(matching.to_naive_datetime_with_offset(0), Err(ParseError::Impossible));

        let mut leap = ymd_hm(1970, 1, 1, 23, 59);
        leap.set_second(60).expect("the leap second");
        let mut counted_as_its_second = leap.clone();
        counted_as_its_second.set_timestamp(86_399).expect("a count of seconds");
        assert_eq!(
            counted_as_its_second.to_naive_datetime_with_offset(0),
            Ok(leap_second_of(date(1970, 1, 1)))
        );
        let mut counted_as_the_next = leap.clone();
        counted_as_the_next.set_timestamp(86_400).expect("a count of seconds");
        assert_eq!(
            counted_as_the_next.to_naive_datetime_with_offset(0),
            Ok(leap_second_of(date(1970, 1, 1)))
        );
        let mut counted_too_late = leap;
        counted_too_late.set_timestamp(86_401).expect("a count of seconds");
        assert_eq!(counted_too_late.to_naive_datetime_with_offset(0), Err(ParseError::Impossible));

        assert_eq!(Parsed::new().to_naive_datetime_with_offset(0), Err(ParseError::NotEnough));
        let date_alone = ymd(1970, 1, 1);
        assert_eq!(date_alone.to_naive_datetime_with_offset(0), Err(ParseError::NotEnough));
    }

    #[test]
    fn a_count_of_seconds_fills_what_is_missing() {
        assert_eq!(
            count(86_400).to_naive_datetime_with_offset(HOUR),
            Ok(at(date(1970, 1, 2), 1, 0, 0))
        );

        let mut agreeing_hour = count(86_400);
        agreeing_hour.set_hour(0).expect("an hour");
        assert_eq!(
            agreeing_hour.to_naive_datetime_with_offset(0),
            Ok(at(date(1970, 1, 2), 0, 0, 0))
        );

        let mut other_hour = count(86_400);
        other_hour.set_hour(5).expect("an hour");
        assert_eq!(other_hour.to_naive_datetime_with_offset(0), Err(ParseError::Impossible));

        for seconds in [86_399, 86_400] {
            let mut leap = count(seconds);
            leap.set_second(60).expect("the leap second");
            assert_eq!(leap.to_naive_datetime_with_offset(0), Ok(leap_second_of(date(1970, 1, 1))));
        }
        let mut leap_far_from_the_count = count(86_398);
        leap_far_from_the_count.set_second(60).expect("the leap second");
        assert_eq!(
            leap_far_from_the_count.to_naive_datetime_with_offset(0),
            Err(ParseError::Impossible)
        );
    }

    #[test]
    fn a_count_of_seconds_does_not_mend_a_wrong_field() {
        let mut missing_day = ymd(2023, 2, 29);
        missing_day.set_timestamp(0).expect("a count of seconds");
        assert_eq!(missing_day.to_naive_datetime_with_offset(0), Err(ParseError::OutOfRange));

        let mut other_quarter = ymd(2024, 3, 15);
        other_quarter.set_quarter(2).expect("a quarter");
        other_quarter.set_timestamp(0).expect("a count of seconds");
        assert_eq!(other_quarter.to_naive_datetime_with_offset(0), Err(ParseError::Impossible));

        assert_eq!(count(i64::MAX).to_naive_datetime_with_offset(1), Err(ParseError::OutOfRange));
        assert_eq!(count(i64::MAX).to_naive_datetime_with_offset(0), Err(ParseError::OutOfRange));
    }

    #[test]
    fn an_instant_with_the_offset_that_was_read() {
        assert_eq!(
            ymd_hm(2024, 3, 15, 10, 0).to_datetime().map(|_| ()),
            Err(ParseError::NotEnough)
        );

        let utc = count(86_400).to_datetime().expect("an instant in UTC");
        assert_eq!((utc.timestamp(), utc.offset().local_minus_utc()), (86_400, 0));

        let mut east_of_utc = ymd_hm(2024, 3, 15, 10, 0);
        east_of_utc.set_offset(i64::from(HOUR)).expect("an offset");
        let instant = east_of_utc.to_datetime().expect("an instant");
        assert_eq!(instant.timestamp(), at(date(2024, 3, 15), 9, 0, 0).and_utc().timestamp());
        assert_eq!(instant.offset().fix().local_minus_utc(), HOUR);

        let mut a_day_east = ymd_hm(2024, 3, 15, 10, 0);
        a_day_east.set_offset(86_400).expect("an offset");
        assert_eq!(a_day_east.to_datetime().map(|_| ()), Err(ParseError::OutOfRange));

        // The last hour there is, an hour west of UTC, is an instant after the last one.
        let mut past_the_instants = ymd_hm(LAST_YEAR, 12, 31, 23, 0);
        past_the_instants.set_offset(i64::from(-HOUR)).expect("an offset");
        assert_eq!(past_the_instants.to_datetime().map(|_| ()), Err(ParseError::Impossible));
    }

    #[test]
    fn an_instant_of_a_local_time_of_a_zone() {
        let zone = SkippingZone;
        let skipped = ymd_hm(2024, 3, 15, 2, 30);
        assert_eq!(
            skipped.to_datetime_with_timezone(&zone).map(|_| ()),
            Err(ParseError::Impossible)
        );

        let single = ymd_hm(2024, 3, 15, 5, 0);
        let instant = single.to_datetime_with_timezone(&zone).expect("one instant");
        assert_eq!(instant.timestamp(), at(date(2024, 3, 15), 4, 0, 0).and_utc().timestamp());

        let mut single_other_offset = single;
        single_other_offset.set_offset(0).expect("an offset");
        assert_eq!(
            single_other_offset.to_datetime_with_timezone(&zone).map(|_| ()),
            Err(ParseError::Impossible)
        );

        let twice = ymd_hm(2024, 3, 15, 3, 30);
        assert_eq!(twice.to_datetime_with_timezone(&zone).map(|_| ()), Err(ParseError::NotEnough));
        for (offset, utc_hour) in [(HOUR, 2), (0, 3)] {
            let mut chosen = twice.clone();
            chosen.set_offset(i64::from(offset)).expect("an offset");
            let instant = chosen.to_datetime_with_timezone(&zone).expect("the chosen instant");
            assert_eq!(
                instant.timestamp(),
                at(date(2024, 3, 15), utc_hour, 30, 0).and_utc().timestamp()
            );
        }
        let mut neither = twice;
        neither.set_offset(i64::from(2 * HOUR)).expect("an offset");
        assert_eq!(
            neither.to_datetime_with_timezone(&zone).map(|_| ()),
            Err(ParseError::Impossible)
        );
    }

    #[test]
    fn a_count_of_seconds_in_a_zone_takes_the_offset_of_that_instant() {
        let zone = SkippingZone;
        let instant = count(0).to_datetime_with_timezone(&zone).expect("an instant");
        assert_eq!(instant.timestamp(), 0);
        assert_eq!(instant.naive_local(), at(date(1970, 1, 1), 1, 0, 0));
        assert_eq!(
            count(i64::MAX).to_datetime_with_timezone(&zone).map(|_| ()),
            Err(ParseError::OutOfRange)
        );
    }
}
