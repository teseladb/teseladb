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
        match zone.from_local_datetime(&datetime) {
            LocalResult::Single(instant) => Ok(instant),
            LocalResult::None => Err(ParseError::Impossible),
            LocalResult::Ambiguous(..) => Err(ParseError::NotEnough),
        }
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
