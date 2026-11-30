//! The civil calendar: the arithmetic of dates of any year, without a clock, a zone or an error of its own (D-202).
//!
//! A day is counted from 1970-01-01, which is day 0; the days before it are negative. The calendar is the
//! Gregorian one for every year, also those before it was adopted.

/// The days of 400 years, the period of the calendar, and the day number of 0000-03-01 with its sign changed:
/// the count starts in March so that the day a leap year adds is the last of its year.
const DAYS_OF_400_YEARS: i64 = 146_097;
const DAYS_TO_EPOCH: i64 = 719_468;

/// Days from 1970-01-01 to `year-month-day` (Howard Hinnant's algorithm, public domain).
#[inline]
#[must_use]
pub const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    era * DAYS_OF_400_YEARS + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year
        - DAYS_TO_EPOCH
}

/// The civil date `(year, month, day)` of a day number since 1970-01-01.
#[inline]
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + DAYS_TO_EPOCH;
    let era = days.div_euclid(DAYS_OF_400_YEARS);
    let day_of_era = days - era * DAYS_OF_400_YEARS;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// Whether a year has a 29th of February.
#[inline]
#[must_use]
pub const fn leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// The days of a month of a year.
#[inline]
#[must_use]
pub const fn month_len(year: i64, month: i64) -> i64 {
    match month {
        2 if leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The weekday of a day number: 0 for Sunday.
#[inline]
#[must_use]
pub fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// The ISO week-numbering year and the week of a day number.
#[inline]
#[must_use]
pub fn iso_week(days: i64) -> (i64, i64) {
    let iso_weekday = (weekday(days) + 6) % 7 + 1;
    // The Thursday of the same ISO week decides its year.
    let thursday = days - iso_weekday + 4;
    let (year, _, _) = civil_from_days(thursday);
    let week = (thursday - days_from_civil(year, 1, 1)) / 7 + 1;
    (year, week)
}

/// The day number of the Monday of ISO week 1 of a year.
#[inline]
#[must_use]
pub fn iso_week_one(year: i64) -> i64 {
    let january_4 = days_from_civil(year, 1, 4);
    january_4 - (weekday(january_4) + 6) % 7
}
