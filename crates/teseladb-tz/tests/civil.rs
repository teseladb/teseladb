//! The civil calendar (D-202): the day number of a date and back, leap years, the length of a month, the day of
//! the week and the ISO week, for any year.

use teseladb_tz::civil::{
    civil_from_days, days_from_civil, iso_week, iso_week_one, leap, month_len, weekday,
};

#[test]
fn the_day_number_of_known_dates() {
    for ((year, month, day), number) in [
        ((1970, 1, 1), 0),
        ((1969, 12, 31), -1),
        ((1970, 3, 1), 59),
        ((2000, 3, 1), 11_017),
        ((2024, 2, 29), 19_782),
        ((2038, 1, 19), 24_855),
        ((1, 1, 1), -719_162),
        ((0, 3, 1), -719_468),
        ((-1, 12, 31), -719_529),
        ((9999, 12, 31), 2_932_896),
    ] {
        assert_eq!(days_from_civil(year, month, day), number, "{year}-{month}-{day}");
        assert_eq!(civil_from_days(number), (year, month, day), "day {number}");
    }
}

#[test]
fn every_day_has_one_date_and_the_dates_follow_one_another() {
    let mut before = civil_from_days(-800_001);
    for number in -800_000..800_000 {
        let (year, month, day) = civil_from_days(number);
        assert_eq!(days_from_civil(year, month, day), number);
        assert!(
            (1..=12).contains(&month) && (1..=month_len(year, month)).contains(&day),
            "day {number}"
        );
        let next = match before {
            (y, 12, 31) => (y + 1, 1, 1),
            (y, m, d) if d == month_len(y, m) => (y, m + 1, 1),
            (y, m, d) => (y, m, d + 1),
        };
        assert_eq!((year, month, day), next, "day {number}");
        before = (year, month, day);
    }
}

#[test]
fn a_year_is_leap_every_four_but_not_every_hundred_unless_every_four_hundred() {
    for (year, is_leap) in [
        (2024, true),
        (2023, false),
        (1900, false),
        (2000, true),
        (0, true),
        (-4, true),
        (-100, false),
        (-400, true),
    ] {
        assert_eq!(leap(year), is_leap, "{year}");
        assert_eq!(month_len(year, 2), if is_leap { 29 } else { 28 }, "February of {year}");
        assert_eq!(
            days_from_civil(year + 1, 1, 1) - days_from_civil(year, 1, 1),
            if is_leap { 366 } else { 365 }
        );
    }
    assert_eq!(
        (1..=12).map(|month| month_len(2023, month)).collect::<Vec<_>>(),
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    );
}

#[test]
fn the_day_of_the_week_counts_from_sunday() {
    // 1970-01-01 was a Thursday.
    assert_eq!(weekday(0), 4);
    assert_eq!(weekday(-1), 3);
    assert_eq!(weekday(days_from_civil(1970, 1, 4)), 0);
    assert_eq!(weekday(days_from_civil(2024, 2, 29)), 4);
    assert_eq!(weekday(days_from_civil(1, 1, 1)), 1);
    assert_eq!((-14..14).map(weekday).collect::<Vec<_>>(), [4, 5, 6, 0, 1, 2, 3].repeat(4));
}

#[test]
fn the_iso_week_takes_its_year_from_its_thursday() {
    for ((year, month, day), week) in [
        ((1970, 1, 1), (1970, 1)),
        ((2021, 1, 3), (2020, 53)),
        ((2021, 1, 4), (2021, 1)),
        ((2024, 12, 29), (2024, 52)),
        ((2024, 12, 30), (2025, 1)),
        ((2026, 1, 1), (2026, 1)),
        ((2027, 1, 1), (2026, 53)),
        ((2016, 1, 3), (2015, 53)),
    ] {
        assert_eq!(iso_week(days_from_civil(year, month, day)), week, "{year}-{month}-{day}");
    }
}

#[test]
fn the_first_iso_week_starts_on_the_monday_of_the_week_of_january_the_fourth() {
    assert_eq!(iso_week_one(2021), days_from_civil(2021, 1, 4));
    assert_eq!(iso_week_one(2020), days_from_civil(2019, 12, 30));
    assert_eq!(iso_week_one(2026), days_from_civil(2025, 12, 29));
    for year in -50..2_500 {
        let monday = iso_week_one(year);
        assert_eq!(weekday(monday), 1, "{year}");
        assert_eq!(iso_week(monday), (year, 1), "{year}");
        assert_eq!(iso_week(monday - 1).0, year - 1, "{year}");
    }
}
