//! The fields of a date and of a time changed one at a time, the instants of a zone from a count since 1970, and the
//! arithmetic of instants that the SQL date functions call (025 FR-012).

use teseladb_columns::array::timezone::Tz;
use teseladb_columns::time::{
    DateTime, Datelike, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone,
    Timelike, Utc,
};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a date of the calendar")
}

#[test]
fn a_field_of_a_date_changes_when_the_calendar_has_the_result() {
    let leap = date(2024, 2, 29);
    assert_eq!(leap.with_year(2028), Some(date(2028, 2, 29)));
    assert_eq!(leap.with_year(2025), None, "2025 has no 29 February");
    assert_eq!(date(2026, 1, 31).with_month(2), None);
    assert_eq!(date(2026, 1, 31).with_month(3), Some(date(2026, 3, 31)));
    assert_eq!(date(2026, 3, 31).with_month0(0), Some(date(2026, 1, 31)));
    assert_eq!(date(2026, 4, 10).with_day(30), Some(date(2026, 4, 30)));
    assert_eq!(date(2026, 4, 10).with_day(31), None);
    assert_eq!(date(2026, 4, 10).with_day0(0), Some(date(2026, 4, 1)));
    assert_eq!(date(2026, 1, 1).with_ordinal(365), Some(date(2026, 12, 31)));
    assert_eq!(date(2026, 1, 1).with_ordinal(366), None);
    assert_eq!(date(2024, 1, 1).with_ordinal(366), Some(date(2024, 12, 31)));
    assert_eq!(date(1, 1, 1).num_days_from_ce(), 1);
    assert_eq!(
        Datelike::num_days_from_ce(&date(2026, 11, 30)),
        date(2026, 11, 30).num_days_from_ce()
    );
    assert_eq!(date(2026, 12, 31).succ_opt(), Some(date(2027, 1, 1)));
    assert_eq!(date(2027, 1, 1).pred_opt(), Some(date(2026, 12, 31)));
    assert_eq!(NaiveDate::MAX.succ_opt(), None);
}

#[test]
fn a_field_of_a_time_changes_when_the_day_has_the_result() {
    let time = NaiveTime::from_hms_nano_opt(10, 20, 30, 400).expect("a time");
    assert_eq!(time.with_hour(23).map(|t| t.hour()), Some(23));
    assert_eq!(time.with_hour(24), None);
    assert_eq!(time.with_minute(0).map(|t| (t.hour(), t.minute(), t.second())), Some((10, 0, 30)));
    assert_eq!(time.with_second(60), None);
    assert_eq!(time.with_nanosecond(0).map(|t| t.nanosecond()), Some(0));
    let moment = NaiveDateTime::new(date(2026, 2, 28), time);
    assert_eq!(moment.with_day(29), None);
    assert_eq!(moment.with_hour(0).map(|m| m.date()), Some(date(2026, 2, 28)));
    assert_eq!(NaiveDateTime::from(date(2026, 2, 28)).time(), NaiveTime::MIN);
    assert!(NaiveDateTime::MIN < NaiveDateTime::MAX);
    assert_eq!(NaiveDateTime::MAX.time(), NaiveTime::MAX);
}

#[test]
fn a_date_and_time_is_read_with_or_without_a_fraction_of_a_second() {
    let moment: NaiveDateTime = "2020-01-02T03:04:05".parse().expect("a date and time");
    assert_eq!((moment.year(), moment.hour(), moment.second()), (2020, 3, 5));
    let moment: NaiveDateTime = "2020-01-02T03:04:05.25".parse().expect("with a fraction");
    assert_eq!(moment.nanosecond(), 250_000_000);
    assert!("2020-01-02 03:04:05".parse::<NaiveDateTime>().is_err());
}

#[test]
fn an_instant_of_a_zone_comes_from_its_count_since_1970_and_its_local_fields() {
    let madrid: Tz = "Europe/Madrid".parse().expect("a zone of the database");
    let summer = madrid.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).single().expect("one instant");
    assert_eq!(summer.timestamp(), 1_782_900_000);
    // The clocks of Madrid skip from 02:00 to 03:00 on the last Sunday of March.
    assert!(matches!(madrid.with_ymd_and_hms(2026, 3, 29, 2, 30, 0), LocalResult::None));
    assert_eq!(Utc.timestamp_opt(1_782_900_000, 0).single(), Some(summer.with_timezone(&Utc)));
    assert!(matches!(Utc.timestamp_opt(0, 2_000_000_000), LocalResult::None));
    assert_eq!(
        Utc.timestamp_millis_opt(1_500).single().map(|d| d.timestamp_subsec_millis()),
        Some(500)
    );
    assert_eq!(Utc.timestamp_micros(-1).single().map(|d| d.timestamp()), Some(-1));
    assert_eq!(madrid.timestamp_nanos(0).hour(), 1, "Madrid is an hour ahead of UTC in winter");
}

#[test]
fn an_instant_moves_by_a_duration_and_changes_its_local_fields() {
    let start: DateTime<Utc> =
        Utc.with_ymd_and_hms(2026, 1, 31, 23, 59, 0).single().expect("an instant");
    assert_eq!((start + TimeDelta::minutes(2)).day(), 1);
    assert_eq!((start - TimeDelta::try_minutes(59).expect("a duration")).minute(), 0);
    assert_eq!(TimeDelta::try_minutes(i64::MAX), None);
    assert_eq!(start.with_month(2), None, "February has no 31st");
    assert_eq!(start.with_day(1).map(|d| d.day()), Some(1));
    assert_eq!(start.with_hour(0).map(|d| d.hour()), Some(0));
    let moment = NaiveDateTime::new(date(2026, 1, 1), NaiveTime::MIN);
    assert_eq!((moment + TimeDelta::days(1)).date(), date(2026, 1, 2));
}
