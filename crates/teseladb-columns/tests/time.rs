//! Tests of the dates and times of the columns (025 research R17): durations, dates, times of day and dates with
//! a time, with the bounds and the rounding the brought code relies on.

use teseladb_columns::time::{
    Days, Duration, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike,
};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a date of the calendar")
}

fn time(hour: u32, minute: u32, second: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(hour, minute, second).expect("a time of the day")
}

mod durations {
    use super::*;

    /// The largest duration is the milliseconds a 64-bit integer counts, and the smallest its opposite.
    const MOST_SECONDS: i64 = i64::MAX / 1_000;

    #[test]
    fn a_duration_is_made_of_any_unit_within_its_bounds() {
        assert_eq!(TimeDelta::try_seconds(90).map(|d| d.num_minutes()), Some(1));
        assert_eq!(
            TimeDelta::try_seconds(MOST_SECONDS).map(|d| d.num_seconds()),
            Some(MOST_SECONDS)
        );
        assert_eq!(TimeDelta::try_seconds(MOST_SECONDS + 1), None);
        assert_eq!(
            TimeDelta::try_seconds(-MOST_SECONDS).map(|d| d.num_seconds()),
            Some(-MOST_SECONDS)
        );
        assert_eq!(TimeDelta::try_seconds(-MOST_SECONDS - 1), None);
        assert_eq!(
            TimeDelta::try_milliseconds(i64::MAX).map(|d| d.num_milliseconds()),
            Some(i64::MAX)
        );
        assert_eq!(
            TimeDelta::try_milliseconds(-i64::MAX).map(|d| d.num_milliseconds()),
            Some(-i64::MAX)
        );
        assert_eq!(TimeDelta::try_milliseconds(i64::MIN), None);
        assert_eq!(TimeDelta::try_days(2).map(|d| d.num_hours()), Some(48));
        assert_eq!(TimeDelta::try_days(i64::MAX), None);
        assert_eq!(TimeDelta::try_days(i64::MAX / 86_400), None);
        assert_eq!(TimeDelta::try_seconds(i64::MIN), None);
        assert_eq!(TimeDelta::try_seconds(i64::MAX), None);
        assert_eq!(TimeDelta::try_hours(i64::MAX), None);
        assert_eq!(TimeDelta::try_hours(i64::MAX / 3_600), None);
        assert_eq!(TimeDelta::try_hours(-3).map(|d| d.num_minutes()), Some(-180));
        assert_eq!(Duration::microseconds(i64::MIN).num_microseconds(), Some(i64::MIN));
        assert_eq!(Duration::nanoseconds(i64::MAX).num_nanoseconds(), Some(i64::MAX));
        assert_eq!(Duration::seconds(3), Duration::milliseconds(3_000));
        assert_eq!(Duration::zero(), Duration::nanoseconds(0));
        assert!(
            Duration::zero().is_zero()
                && !Duration::nanoseconds(1).is_zero()
                && !Duration::seconds(1).is_zero()
        );
    }

    #[test]
    #[should_panic(expected = "TimeDelta::seconds out of bounds")]
    fn a_duration_out_of_its_bounds_is_not_made() {
        let _ = TimeDelta::seconds(i64::MAX);
    }

    #[test]
    fn a_duration_counts_in_each_unit_towards_zero() {
        let negative = Duration::milliseconds(-1_500);
        assert_eq!(
            (negative.num_seconds(), negative.num_milliseconds(), negative.subsec_nanos()),
            (-1, -1_500, -500_000_000)
        );
        let positive = Duration::nanoseconds(1_999_999_999);
        assert_eq!(
            (positive.num_seconds(), positive.num_milliseconds(), positive.subsec_nanos()),
            (1, 1_999, 999_999_999)
        );
        assert_eq!(Duration::seconds(-86_399).num_days(), 0);
        assert_eq!(Duration::seconds(-86_400).num_days(), -1);
        assert_eq!(Duration::seconds(MOST_SECONDS).num_microseconds(), None);
        assert_eq!(Duration::seconds(MOST_SECONDS).num_nanoseconds(), None);
        assert_eq!(Duration::microseconds(-1).num_nanoseconds(), Some(-1_000));
    }

    #[test]
    fn durations_add_and_subtract_within_their_bounds() {
        let (second, most) = (Duration::seconds(1), Duration::milliseconds(i64::MAX));
        assert_eq!(second + Duration::milliseconds(500), Duration::milliseconds(1_500));
        assert_eq!(second - Duration::milliseconds(1_500), Duration::milliseconds(-500));
        assert_eq!(-second, Duration::seconds(-1));
        assert_eq!(most.checked_add(&Duration::nanoseconds(1)), None);
        assert_eq!((-most).checked_sub(&Duration::nanoseconds(1)), None);
        assert_eq!(most.checked_sub(&most), Some(Duration::zero()));
        assert!(
            Duration::seconds(-1) < Duration::zero() && Duration::nanoseconds(1) > Duration::zero()
        );
    }
}

mod dates {
    use super::*;

    #[test]
    fn a_date_is_a_day_of_the_calendar_within_its_bounds() {
        assert_eq!(NaiveDate::from_ymd_opt(2024, 2, 29), Some(date(2024, 2, 29)));
        for (year, month, day) in
            [(2023, 2, 29), (2024, 13, 1), (2024, 0, 1), (2024, 4, 31), (2024, 1, 0)]
        {
            assert_eq!(NaiveDate::from_ymd_opt(year, month, day), None, "{year}-{month}-{day}");
        }
        assert_eq!(NaiveDate::MIN, date(-262_143, 1, 1));
        assert_eq!(NaiveDate::MAX, date(262_142, 12, 31));
        assert_eq!(NaiveDate::from_ymd_opt(262_143, 1, 1), None);
        assert_eq!(NaiveDate::from_ymd_opt(-262_144, 12, 31), None);
        assert_eq!(NaiveDate::default(), date(1970, 1, 1));
        let d = date(-44, 3, 15);
        assert_eq!((d.year(), d.month(), d.day()), (-44, 3, 15));
        assert!(date(1999, 12, 31) < date(2000, 1, 1));
    }

    #[test]
    fn a_date_is_counted_from_the_first_day_of_the_year_one_or_from_1970() {
        assert_eq!(NaiveDate::from_num_days_from_ce_opt(1), Some(date(1, 1, 1)));
        assert_eq!(NaiveDate::from_num_days_from_ce_opt(719_163), Some(date(1970, 1, 1)));
        assert_eq!(NaiveDate::from_num_days_from_ce_opt(0), Some(date(0, 12, 31)));
        assert_eq!(NaiveDate::from_num_days_from_ce_opt(i32::MAX), None);
        assert_eq!(NaiveDate::from_num_days_from_ce_opt(i32::MIN), None);
        assert_eq!(date(1970, 1, 1).num_days_from_ce(), 719_163);
        assert_eq!(NaiveDate::from_epoch_days(19_782), Some(date(2024, 2, 29)));
        assert_eq!(NaiveDate::from_epoch_days(-1), Some(date(1969, 12, 31)));
        assert_eq!(NaiveDate::from_epoch_days(i32::MAX), None);
        assert_eq!(date(2024, 2, 29).to_epoch_days(), 19_782);
        assert_eq!(
            (
                date(2024, 1, 1).ordinal(),
                date(2024, 12, 31).ordinal(),
                date(2023, 12, 31).ordinal()
            ),
            (1, 366, 365)
        );
    }

    #[test]
    fn a_duration_moves_a_date_by_its_whole_days() {
        let d = date(2024, 2, 28);
        assert_eq!(d.checked_add_signed(Duration::days(2)), Some(date(2024, 3, 1)));
        assert_eq!(d.checked_sub_signed(Duration::days(59)), Some(date(2023, 12, 31)));
        assert_eq!(d.checked_add_signed(Duration::seconds(86_399)), Some(d));
        assert_eq!(d.checked_add_signed(Duration::seconds(-86_399)), Some(d));
        assert_eq!(NaiveDate::MAX.checked_add_signed(Duration::days(1)), None);
        assert_eq!(NaiveDate::MIN.checked_sub_signed(Duration::days(1)), None);
        assert_eq!(d.checked_add_signed(Duration::milliseconds(i64::MAX)), None);
        assert_eq!(date(2024, 3, 1).signed_duration_since(d), Duration::days(2));
        assert_eq!(
            (date(2024, 3, 1) - d, d - date(2024, 3, 1)),
            (Duration::days(2), Duration::days(-2))
        );
        assert_eq!(d.signed_duration_since(date(2024, 3, 1)).num_days(), -2);
        assert_eq!(NaiveDate::MAX.signed_duration_since(NaiveDate::MIN).num_days(), 191_491_528);
    }

    #[test]
    fn days_and_months_move_a_date() {
        let d = date(2024, 1, 31);
        assert_eq!(d.checked_add_days(Days::new(30)), Some(date(2024, 3, 1)));
        assert_eq!(d.checked_sub_days(Days::new(31)), Some(date(2023, 12, 31)));
        assert_eq!(NaiveDate::MAX.checked_add_days(Days::new(1)), None);
        assert_eq!(d.checked_add_days(Days::new(u64::MAX)), None);
        // A month that is shorter takes its last day.
        assert_eq!(d.checked_add_months(Months::new(1)), Some(date(2024, 2, 29)));
        assert_eq!(d.checked_add_months(Months::new(13)), Some(date(2025, 2, 28)));
        assert_eq!(d.checked_sub_months(Months::new(2)), Some(date(2023, 11, 30)));
        assert_eq!(d.checked_add_months(Months::new(0)), Some(d));
        assert_eq!(date(2024, 12, 15).checked_add_months(Months::new(1)), Some(date(2025, 1, 15)));
        assert_eq!(date(2024, 1, 15).checked_sub_months(Months::new(1)), Some(date(2023, 12, 15)));
        assert_eq!(NaiveDate::MAX.checked_add_months(Months::new(1)), None);
        assert_eq!(NaiveDate::MIN.checked_sub_months(Months::new(1)), None);
        assert_eq!(d.checked_add_months(Months::new(u32::MAX)), None);
        assert_eq!((Months::new(7).as_u32(), Days::new(9)), (7, Days::new(9)));
    }

    #[test]
    fn a_date_is_written_with_its_year_month_and_day() {
        assert_eq!(date(2024, 2, 9).to_string(), "2024-02-09");
        assert_eq!(date(987, 12, 31).to_string(), "0987-12-31");
        assert_eq!(date(-1, 1, 1).to_string(), "-0001-01-01");
        assert_eq!(date(10_000, 1, 1).to_string(), "+10000-01-01");
        assert_eq!(format!("{:?}", date(2024, 2, 9)), "2024-02-09");
    }
}

mod times {
    use super::*;

    #[test]
    fn a_time_of_day_is_made_of_its_parts_or_of_its_seconds() {
        let t = NaiveTime::from_hms_nano_opt(23, 59, 58, 123_456_789).expect("a time of the day");
        assert_eq!((t.hour(), t.minute(), t.second(), t.nanosecond()), (23, 59, 58, 123_456_789));
        assert_eq!(t.num_seconds_from_midnight(), 86_398);
        assert_eq!(NaiveTime::from_num_seconds_from_midnight_opt(86_398, 123_456_789), Some(t));
        assert_eq!(
            NaiveTime::from_hms_milli_opt(1, 2, 3, 4),
            NaiveTime::from_hms_nano_opt(1, 2, 3, 4_000_000)
        );
        assert_eq!(
            NaiveTime::from_hms_micro_opt(1, 2, 3, 4),
            NaiveTime::from_hms_nano_opt(1, 2, 3, 4_000)
        );
        assert_eq!(NaiveTime::default(), time(0, 0, 0));
        assert_eq!(NaiveTime::MIN, time(0, 0, 0));
        for (hour, minute, second) in [(24, 0, 0), (0, 60, 0), (0, 0, 60)] {
            assert_eq!(
                NaiveTime::from_hms_opt(hour, minute, second),
                None,
                "{hour}:{minute}:{second}"
            );
        }
        assert_eq!(NaiveTime::from_num_seconds_from_midnight_opt(86_400, 0), None);
        assert!(time(1, 0, 0) < time(1, 0, 1));
    }

    #[test]
    fn the_second_a_day_may_gain_is_a_fraction_past_the_last_of_a_minute() {
        // A leap second is the second 59 of a minute with a fraction of a second or more.
        let leap = NaiveTime::from_hms_nano_opt(23, 59, 59, 1_500_000_000).expect("a leap second");
        assert_eq!((leap.second(), leap.nanosecond()), (59, 1_500_000_000));
        assert_eq!(
            NaiveTime::from_num_seconds_from_midnight_opt(86_399, 1_999_999_999)
                .map(|t| t.nanosecond()),
            Some(1_999_999_999)
        );
        assert_eq!(NaiveTime::from_hms_nano_opt(23, 59, 58, 1_000_000_000), None);
        assert_eq!(NaiveTime::from_hms_nano_opt(23, 59, 59, 2_000_000_000), None);
    }

    #[test]
    fn a_time_of_day_is_written_with_the_digits_its_fraction_needs() {
        assert_eq!(time(7, 5, 9).to_string(), "07:05:09");
        assert_eq!(
            NaiveTime::from_hms_milli_opt(7, 5, 9, 120).map(|t| t.to_string()).as_deref(),
            Some("07:05:09.120")
        );
        assert_eq!(
            NaiveTime::from_hms_micro_opt(7, 5, 9, 120).map(|t| t.to_string()).as_deref(),
            Some("07:05:09.000120")
        );
        assert_eq!(
            NaiveTime::from_hms_nano_opt(7, 5, 9, 120).map(|t| t.to_string()).as_deref(),
            Some("07:05:09.000000120")
        );
        assert_eq!(
            NaiveTime::from_hms_nano_opt(23, 59, 59, 1_000_000_000)
                .map(|t| t.to_string())
                .as_deref(),
            Some("23:59:60")
        );
        assert_eq!(format!("{:?}", time(7, 5, 9)), "07:05:09");
    }
}

mod dates_with_a_time {
    use super::*;

    fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> NaiveDateTime {
        NaiveDateTime::new(date(year, month, day), time(hour, minute, second))
    }

    #[test]
    fn a_date_takes_a_time() {
        let whole = at(2024, 2, 29, 13, 4, 5);
        assert_eq!((whole.date(), whole.time()), (date(2024, 2, 29), time(13, 4, 5)));
        assert_eq!(date(2024, 2, 29).and_time(time(13, 4, 5)), whole);
        assert_eq!(date(2024, 2, 29).and_hms_opt(13, 4, 5), Some(whole));
        assert_eq!(date(2024, 2, 29).and_hms_opt(24, 0, 0), None);
        assert_eq!(
            date(2024, 2, 29).and_hms_milli_opt(13, 4, 5, 6).map(|w| w.time().nanosecond()),
            Some(6_000_000)
        );
        assert_eq!(
            date(2024, 2, 29).and_hms_micro_opt(13, 4, 5, 6).map(|w| w.time().nanosecond()),
            Some(6_000)
        );
        assert_eq!(
            date(2024, 2, 29).and_hms_nano_opt(13, 4, 5, 6).map(|w| w.time().nanosecond()),
            Some(6)
        );
        assert_eq!(NaiveDateTime::default(), at(1970, 1, 1, 0, 0, 0));
        assert!(at(2024, 2, 29, 23, 59, 59) < at(2024, 3, 1, 0, 0, 0));
    }

    #[test]
    fn a_duration_moves_a_date_with_a_time_across_days() {
        let whole = at(2024, 2, 28, 23, 0, 0);
        assert_eq!(whole.checked_add_signed(Duration::hours(26)), Some(at(2024, 3, 1, 1, 0, 0)));
        assert_eq!(
            whole.checked_sub_signed(Duration::hours(24 * 59 + 23)),
            Some(at(2023, 12, 31, 0, 0, 0))
        );
        assert_eq!(
            whole.checked_add_signed(Duration::nanoseconds(-1)).map(|w| w.time().nanosecond()),
            Some(999_999_999)
        );
        assert_eq!(
            NaiveDate::MAX
                .and_hms_opt(23, 59, 59)
                .and_then(|w| w.checked_add_signed(Duration::seconds(1))),
            None
        );
        assert_eq!(
            NaiveDate::MIN
                .and_hms_opt(0, 0, 0)
                .and_then(|w| w.checked_sub_signed(Duration::nanoseconds(1))),
            None
        );
        assert_eq!(at(2024, 3, 1, 1, 0, 0).signed_duration_since(whole), Duration::hours(26));
        assert_eq!(whole.signed_duration_since(at(2024, 3, 1, 1, 0, 0)), Duration::hours(-26));
    }

    #[test]
    fn a_duration_leaves_a_leap_second_or_stays_inside_it() {
        // Half a second into the second that 2016 gained at its end.
        let leap =
            date(2016, 12, 31).and_hms_nano_opt(23, 59, 59, 1_500_000_000).expect("a leap second");
        let moved = |nanoseconds: i64| {
            leap.checked_add_signed(Duration::nanoseconds(nanoseconds)).expect("within the bounds")
        };
        assert_eq!(moved(0), leap);
        assert_eq!(moved(250_000_000).time().nanosecond(), 1_750_000_000);
        assert_eq!(moved(-250_000_000).time().nanosecond(), 1_250_000_000);
        assert_eq!(moved(500_000_000), at(2017, 1, 1, 0, 0, 0));
        assert_eq!(moved(1_500_000_000), at(2017, 1, 1, 0, 0, 1));
        assert_eq!(
            moved(-750_000_000),
            date(2016, 12, 31).and_hms_milli_opt(23, 59, 59, 750).expect("a time")
        );
        assert_eq!(
            moved(-1_000_000_000),
            date(2016, 12, 31).and_hms_milli_opt(23, 59, 59, 500).expect("a time")
        );
        assert_eq!(
            leap.checked_sub_signed(Duration::seconds(60)),
            date(2016, 12, 31).and_hms_milli_opt(23, 59, 0, 500)
        );
    }

    #[test]
    fn the_time_between_two_instants_counts_a_leap_second_of_their_day() {
        let before = date(2016, 12, 31).and_hms_opt(23, 59, 59).expect("a time");
        let leap =
            date(2016, 12, 31).and_hms_nano_opt(23, 59, 59, 1_500_000_000).expect("a leap second");
        let noon = date(2016, 12, 31).and_hms_opt(12, 0, 0).expect("a time");
        assert_eq!(leap.signed_duration_since(before), Duration::milliseconds(1_500));
        assert_eq!(before.signed_duration_since(leap), Duration::milliseconds(-1_500));
        assert_eq!(leap.signed_duration_since(leap), Duration::zero());
        assert_eq!(
            leap.signed_duration_since(noon),
            Duration::milliseconds(12 * 3_600_000 - 1_000 + 1_500)
        );
        assert_eq!(
            noon.signed_duration_since(leap),
            Duration::milliseconds(-(12 * 3_600_000 - 1_000 + 1_500))
        );
        // The second a minute gains is counted between two times of its day that it lies between.
        let gained =
            date(2016, 12, 31).and_hms_nano_opt(12, 0, 59, 1_500_000_000).expect("a leap second");
        assert_eq!(
            at(2016, 12, 31, 12, 1, 0).signed_duration_since(gained),
            Duration::milliseconds(500)
        );
        assert_eq!(
            gained.signed_duration_since(at(2016, 12, 31, 12, 1, 0)),
            Duration::milliseconds(-500)
        );
        // A day is counted as 86,400 seconds, with or without the second it gained, as the original counts it.
        assert_eq!(
            at(2017, 1, 1, 0, 0, 0).signed_duration_since(leap),
            Duration::milliseconds(-500)
        );
    }

    #[test]
    fn months_and_days_move_the_date_and_keep_the_time() {
        let whole = at(2024, 1, 31, 8, 30, 0);
        assert_eq!(whole.checked_add_months(Months::new(1)), Some(at(2024, 2, 29, 8, 30, 0)));
        assert_eq!(whole.checked_sub_months(Months::new(2)), Some(at(2023, 11, 30, 8, 30, 0)));
        assert_eq!(whole.checked_add_days(Days::new(1)), Some(at(2024, 2, 1, 8, 30, 0)));
        assert_eq!(whole.checked_sub_days(Days::new(31)), Some(at(2023, 12, 31, 8, 30, 0)));
        assert_eq!(NaiveDate::MAX.and_time(time(1, 0, 0)).checked_add_days(Days::new(1)), None);
    }

    #[test]
    fn a_date_with_a_time_is_written_with_a_space_or_a_letter_between() {
        let whole = date(2024, 2, 9).and_hms_milli_opt(7, 5, 9, 120).expect("a time of the day");
        assert_eq!(whole.to_string(), "2024-02-09 07:05:09.120");
        assert_eq!(format!("{whole:?}"), "2024-02-09T07:05:09.120");
    }
}

mod instants {
    use super::*;
    use teseladb_columns::time::{DateTime, FixedOffset, LocalResult, Offset, TimeZone, Utc};

    fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        date(year, month, day)
            .and_hms_opt(hour, minute, second)
            .expect("a time of the day")
            .and_utc()
    }

    #[test]
    fn an_instant_is_counted_from_1970_in_any_unit() {
        let instant =
            DateTime::from_timestamp(1_709_211_845, 123_456_789).expect("within the bounds");
        assert_eq!(
            instant.naive_utc(),
            date(2024, 2, 29).and_hms_nano_opt(13, 4, 5, 123_456_789).expect("a time")
        );
        assert_eq!(instant.timestamp(), 1_709_211_845);
        assert_eq!(instant.timestamp_millis(), 1_709_211_845_123);
        assert_eq!(instant.timestamp_micros(), 1_709_211_845_123_456);
        assert_eq!(instant.timestamp_nanos_opt(), Some(1_709_211_845_123_456_789));
        assert_eq!(instant.timestamp_subsec_nanos(), 123_456_789);
        assert_eq!(
            (instant.timestamp_subsec_millis(), instant.timestamp_subsec_micros()),
            (123, 123_456)
        );
        assert_eq!(
            DateTime::from_timestamp_millis(1_709_211_845_123).map(|i| i.timestamp_subsec_nanos()),
            Some(123_000_000)
        );
        assert_eq!(
            DateTime::from_timestamp_micros(1_709_211_845_123_456)
                .map(|i| i.timestamp_subsec_nanos()),
            Some(123_456_000)
        );
        assert_eq!(DateTime::from_timestamp_nanos(1_709_211_845_123_456_789), instant);
        assert_eq!(DateTime::UNIX_EPOCH, utc(1970, 1, 1, 0, 0, 0));
        assert_eq!(DateTime::<Utc>::default(), DateTime::UNIX_EPOCH);
    }

    #[test]
    fn an_instant_before_1970_counts_down() {
        let instant = DateTime::from_timestamp(-1, 999_000_000).expect("within the bounds");
        assert_eq!(
            instant.naive_utc(),
            date(1969, 12, 31).and_hms_milli_opt(23, 59, 59, 999).expect("a time")
        );
        assert_eq!(
            (instant.timestamp(), instant.timestamp_millis(), instant.timestamp_micros()),
            (-1, -1, -1_000)
        );
        assert_eq!(instant.timestamp_nanos_opt(), Some(-1_000_000));
        assert_eq!(DateTime::from_timestamp_millis(-1), Some(instant));
        assert_eq!(DateTime::from_timestamp_micros(-1_000), Some(instant));
        assert_eq!(DateTime::from_timestamp_nanos(-1_000_000), instant);
        assert_eq!(DateTime::from_timestamp_nanos(i64::MIN).timestamp_nanos_opt(), Some(i64::MIN));
        assert_eq!(DateTime::from_timestamp_nanos(i64::MAX).timestamp_nanos_opt(), Some(i64::MAX));
    }

    #[test]
    fn an_instant_out_of_the_dates_there_are_is_absent() {
        assert_eq!(DateTime::from_timestamp(i64::MAX, 0), None);
        assert_eq!(DateTime::from_timestamp(i64::MIN, 0), None);
        assert_eq!(DateTime::from_timestamp(0, 2_000_000_000), None);
        assert_eq!(DateTime::from_timestamp(0, 1_000_000_000), None);
        assert_eq!(
            DateTime::from_timestamp(59, 1_000_000_000).map(|i| i.timestamp_subsec_nanos()),
            Some(1_000_000_000)
        );
        assert_eq!(DateTime::from_timestamp_millis(i64::MAX), None);
        assert_eq!(DateTime::from_timestamp_micros(i64::MAX), None);
        assert_eq!(
            DateTime::from_timestamp_micros(i64::MAX / 2).map(|i| i.timestamp_micros()),
            Some(i64::MAX / 2)
        );
        let last = NaiveDate::MAX.and_hms_opt(23, 59, 59).expect("a time").and_utc();
        assert_eq!(DateTime::from_timestamp(last.timestamp(), 0), Some(last));
        assert_eq!(DateTime::from_timestamp(last.timestamp() + 1, 0), None);
        assert_eq!(last.timestamp_nanos_opt(), None);
    }

    #[test]
    fn a_fixed_offset_is_seconds_east_of_utc_under_a_day() {
        let east = FixedOffset::east_opt(5 * 3_600 + 30 * 60).expect("under a day");
        let west = FixedOffset::west_opt(8 * 3_600).expect("under a day");
        assert_eq!((east.local_minus_utc(), east.utc_minus_local()), (19_800, -19_800));
        assert_eq!((west.local_minus_utc(), west.utc_minus_local()), (-28_800, 28_800));
        assert_eq!(
            (east.to_string(), west.to_string()),
            ("+05:30".to_string(), "-08:00".to_string())
        );
        assert_eq!(
            FixedOffset::east_opt(4_772).map(|offset| offset.to_string()).as_deref(),
            Some("+01:19:32")
        );
        assert_eq!(format!("{east:?}"), "+05:30");
        assert_eq!(FixedOffset::east_opt(86_400), None);
        assert_eq!(FixedOffset::east_opt(-86_400), None);
        assert_eq!(FixedOffset::west_opt(86_400), None);
        assert_eq!(
            FixedOffset::east_opt(86_399).map(|offset| offset.local_minus_utc()),
            Some(86_399)
        );
        assert_eq!((east.fix(), Utc.fix()), (east, FixedOffset::east_opt(0).expect("zero")));
        assert_eq!((Utc.to_string(), format!("{Utc:?}")), ("UTC".to_string(), "Z".to_string()));
    }

    #[test]
    fn an_instant_reads_as_the_local_time_of_its_zone() {
        let instant = utc(2024, 2, 29, 22, 4, 5);
        let east = FixedOffset::east_opt(9 * 3_600).expect("under a day");
        let local = instant.with_timezone(&east);
        assert_eq!(local.naive_utc(), instant.naive_utc());
        assert_eq!(local.naive_local(), date(2024, 3, 1).and_hms_opt(7, 4, 5).expect("a time"));
        assert_eq!((local.date_naive(), local.time()), (date(2024, 3, 1), time(7, 4, 5)));
        assert_eq!((local.offset(), local.timezone()), (&east, east));
        assert_eq!(local.timestamp(), instant.timestamp());
        assert_eq!(local.to_utc(), instant);
        assert_eq!(local.fixed_offset(), local);
        // The parts of its time of day are those of its local time.
        assert_eq!(
            (local.hour(), local.minute(), local.second(), local.nanosecond()),
            (7, 4, 5, 0)
        );
        assert_eq!(
            (instant.hour(), local.num_seconds_from_midnight()),
            (22, 7 * 3_600 + 4 * 60 + 5)
        );
        // Two instants are the same whatever zone each is read in.
        assert_eq!(
            local,
            instant.with_timezone(&FixedOffset::west_opt(3_600).expect("under a day"))
        );
        assert!(local < utc(2024, 2, 29, 22, 4, 6).with_timezone(&east));
    }

    #[test]
    fn a_local_time_of_a_fixed_offset_is_one_instant() {
        let east = FixedOffset::east_opt(9 * 3_600).expect("under a day");
        let local = date(2024, 3, 1).and_hms_opt(7, 4, 5).expect("a time");
        assert_eq!(
            east.from_local_datetime(&local).single(),
            Some(utc(2024, 2, 29, 22, 4, 5).with_timezone(&east))
        );
        assert_eq!(east.from_utc_datetime(&local).naive_utc(), local);
        assert_eq!(east.offset_from_utc_datetime(&local), east);
        assert_eq!(east.offset_from_local_datetime(&local), LocalResult::Single(east));
        assert_eq!(Utc.from_utc_datetime(&local), local.and_utc());
        assert_eq!(Utc.from_local_datetime(&local), LocalResult::Single(local.and_utc()));
        assert_eq!(
            local.and_local_timezone(east).single().map(|i| i.timestamp()),
            Some(1_709_244_245)
        );
        // A local time out of the dates there are, once moved to UTC, is no instant.
        let first = NaiveDate::MIN.and_hms_opt(0, 0, 0).expect("a time");
        assert_eq!(east.from_local_datetime(&first), LocalResult::None);
    }

    #[test]
    fn the_instants_of_a_local_time_are_none_one_or_two() {
        let (none, one, two) =
            (LocalResult::<u8>::None, LocalResult::Single(1_u8), LocalResult::Ambiguous(1_u8, 2));
        assert_eq!((none.single(), one.single(), two.single()), (None, Some(1), None));
        assert_eq!((none.earliest(), one.earliest(), two.earliest()), (None, Some(1), Some(1)));
        assert_eq!((none.latest(), one.latest(), two.latest()), (None, Some(1), Some(2)));
        assert_eq!(two.map(|value| value * 10), LocalResult::Ambiguous(10, 20));
        assert_eq!(
            (one.map(|value| value + 1), none.map(|value| value + 1)),
            (LocalResult::Single(2), LocalResult::None)
        );
    }

    #[test]
    fn a_duration_moves_an_instant_and_keeps_its_zone() {
        let east = FixedOffset::east_opt(9 * 3_600).expect("under a day");
        let instant = utc(2024, 2, 29, 22, 4, 5).with_timezone(&east);
        let later = instant.checked_add_signed(Duration::hours(2)).expect("within the bounds");
        assert_eq!(
            (later.naive_local(), later.offset()),
            (date(2024, 3, 1).and_hms_opt(9, 4, 5).expect("a time"), &east)
        );
        assert_eq!(
            instant.checked_sub_signed(Duration::hours(2)).map(|i| i.timestamp()),
            Some(instant.timestamp() - 7_200)
        );
        assert_eq!(later.signed_duration_since(instant), Duration::hours(2));
        assert_eq!(instant.signed_duration_since(later.to_utc()), Duration::hours(-2));
        assert_eq!(
            NaiveDate::MAX
                .and_hms_opt(23, 59, 59)
                .expect("a time")
                .and_utc()
                .checked_add_signed(Duration::seconds(1)),
            None
        );
    }

    #[test]
    fn an_instant_is_written_with_its_local_time_and_its_offset() {
        let instant = date(2024, 2, 29).and_hms_milli_opt(22, 4, 5, 120).expect("a time").and_utc();
        let east = instant.with_timezone(&FixedOffset::east_opt(9 * 3_600).expect("under a day"));
        assert_eq!(instant.to_string(), "2024-02-29 22:04:05.120 UTC");
        assert_eq!(east.to_string(), "2024-03-01 07:04:05.120 +09:00");
        assert_eq!(format!("{instant:?}"), "2024-02-29T22:04:05.120Z");
        assert_eq!(format!("{east:?}"), "2024-03-01T07:04:05.120+09:00");
        assert_eq!(instant.to_rfc3339(), "2024-02-29T22:04:05.120+00:00");
        assert_eq!(east.to_rfc3339(), "2024-03-01T07:04:05.120+09:00");
        assert_eq!(utc(987, 1, 2, 3, 4, 5).to_rfc3339(), "0987-01-02T03:04:05+00:00");
        let west = instant
            .with_timezone(&FixedOffset::west_opt(3 * 3_600 + 30 * 60).expect("under a day"));
        assert_eq!(west.to_rfc3339(), "2024-02-29T18:34:05.120-03:30");
        // An offset with seconds is written to its nearest minute.
        let odd = instant.with_timezone(&FixedOffset::east_opt(4_772).expect("under a day"));
        assert_eq!(odd.to_rfc3339(), "2024-02-29T23:23:37.120+01:20");
    }

    #[test]
    fn months_and_days_move_an_instant_by_the_date_of_its_zone() {
        let east = FixedOffset::east_opt(9 * 3_600).expect("under a day");
        let local =
            |year, month, day| date(year, month, day).and_hms_opt(0, 30, 0).expect("a time");
        // Half past midnight of the 31st of January in the zone is still the 30th in UTC: it is the local date
        // that moves.
        let instant = east.from_local_datetime(&local(2024, 1, 31)).single().expect("one instant");
        assert_eq!(instant.naive_utc().date(), date(2024, 1, 30));
        assert_eq!(
            instant.checked_add_months(Months::new(1)).map(|i| i.naive_local()),
            Some(local(2024, 2, 29))
        );
        assert_eq!(
            instant.checked_sub_months(Months::new(2)).map(|i| i.naive_local()),
            Some(local(2023, 11, 30))
        );
        assert_eq!(
            instant.checked_add_days(Days::new(1)).map(|i| i.naive_local()),
            Some(local(2024, 2, 1))
        );
        assert_eq!(
            instant.checked_sub_days(Days::new(31)).map(|i| i.naive_local()),
            Some(local(2023, 12, 31))
        );
        assert_eq!(instant.checked_add_months(Months::new(1)).map(|i| *i.offset()), Some(east));
        let last = NaiveDate::MAX.and_hms_opt(12, 0, 0).expect("a time").and_utc();
        assert_eq!(last.checked_add_days(Days::new(1)), None);
        assert_eq!(last.checked_add_months(Months::new(1)), None);
        let first = NaiveDate::MIN.and_hms_opt(12, 0, 0).expect("a time").and_utc();
        assert_eq!(first.checked_sub_days(Days::new(1)), None);
        assert_eq!(first.checked_sub_months(Months::new(1)), None);
    }

    #[test]
    fn instants_are_ordered_and_told_apart_by_when_they_are() {
        let east = FixedOffset::east_opt(9 * 3_600).expect("under a day");
        let mut instants =
            [utc(2024, 3, 1, 0, 0, 0), utc(2024, 2, 29, 22, 4, 5), utc(2024, 2, 29, 22, 4, 4)];
        instants.sort();
        assert_eq!(
            instants,
            [utc(2024, 2, 29, 22, 4, 4), utc(2024, 2, 29, 22, 4, 5), utc(2024, 3, 1, 0, 0, 0)]
        );
        let seen: std::collections::HashSet<_> =
            instants.iter().map(|instant| instant.with_timezone(&east)).collect();
        assert_eq!(seen.len(), 3);
        assert!(seen.contains(&utc(2024, 3, 1, 0, 0, 0).with_timezone(&east)));
        let instant = utc(2024, 2, 29, 22, 4, 5);
        assert_eq!(instant.cmp(&utc(2024, 3, 1, 0, 0, 0)), std::cmp::Ordering::Less);
        assert_eq!(instants.iter().max(), Some(&utc(2024, 3, 1, 0, 0, 0)));
        assert_eq!(instant.timezone(), Utc);
        assert_eq!(instant.checked_add_signed(Duration::hours(2)), Some(utc(2024, 3, 1, 0, 4, 5)));
        assert_eq!(FixedOffset::west_opt(-86_400), None);
    }
}

mod calendar {
    use teseladb_columns::time::{Datelike, FixedOffset, NaiveDate, TimeZone, Utc, Weekday};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a date of the calendar")
    }

    #[test]
    fn a_date_has_its_weekday_from_any_day_of_the_week() {
        // The first of January of 1970 was a Thursday.
        let days = [
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
        ];
        for (offset, expected) in days.into_iter().enumerate() {
            assert_eq!(date(1970, 1, 1 + offset as u32).weekday(), expected);
        }
        assert_eq!(date(2024, 2, 29).weekday(), Weekday::Thu);
        assert_eq!(date(1, 1, 1).weekday(), Weekday::Mon);
        assert_eq!(date(-1, 12, 31).weekday(), Weekday::Fri);
    }

    #[test]
    fn a_weekday_counts_its_days_from_monday_or_from_sunday() {
        assert_eq!(
            (Weekday::Mon.num_days_from_monday(), Weekday::Mon.num_days_from_sunday()),
            (0, 1)
        );
        assert_eq!(
            (Weekday::Sun.num_days_from_monday(), Weekday::Sun.num_days_from_sunday()),
            (6, 0)
        );
        assert_eq!(
            (Weekday::Sat.num_days_from_monday(), Weekday::Sat.num_days_from_sunday()),
            (5, 6)
        );
    }

    #[test]
    fn the_week_of_a_date_near_the_new_year_may_be_of_another_year() {
        let week = |year, month, day| {
            let week = date(year, month, day).iso_week();
            (week.year(), week.week())
        };
        assert_eq!(week(2024, 2, 29), (2024, 9));
        // The year 2021 started on a Friday: its first days are of the last week of 2020, which had 53.
        assert_eq!(week(2021, 1, 1), (2020, 53));
        assert_eq!(week(2021, 1, 4), (2021, 1));
        // The last days of 2024 are of the first week of 2025.
        assert_eq!(week(2024, 12, 30), (2025, 1));
        assert_eq!(week(2026, 12, 31), (2026, 53));
    }

    #[test]
    fn a_date_has_its_quarter_and_its_day_of_the_year() {
        assert_eq!((date(2024, 1, 1).quarter(), date(2024, 1, 1).ordinal()), (1, 1));
        assert_eq!((date(2024, 3, 31).quarter(), date(2024, 4, 1).quarter()), (1, 2));
        assert_eq!((date(2024, 12, 31).quarter(), date(2024, 12, 31).ordinal()), (4, 366));
        assert_eq!(date(2023, 12, 31).ordinal(), 365);
    }

    #[test]
    fn a_date_with_a_time_and_an_instant_have_the_date_their_clocks_show() {
        let late = date(2024, 12, 31).and_hms_opt(23, 30, 0).expect("a time of day");
        assert_eq!((late.year(), late.month(), late.day(), late.ordinal()), (2024, 12, 31, 366));
        assert_eq!(
            (late.weekday(), late.quarter(), late.iso_week().year()),
            (Weekday::Tue, 4, 2025)
        );

        // Half an hour before midnight in UTC is the next day an hour to the east.
        let instant = Utc.from_utc_datetime(&late);
        let east =
            instant.with_timezone(&FixedOffset::east_opt(3_600).expect("an offset under a day"));
        assert_eq!((instant.year(), instant.day(), instant.weekday()), (2024, 31, Weekday::Tue));
        assert_eq!((east.year(), east.month(), east.day(), east.ordinal()), (2025, 1, 1, 1));
        assert_eq!((east.weekday(), east.quarter(), east.iso_week().week()), (Weekday::Wed, 1, 1));
    }
}

mod edges {
    use teseladb_columns::time::{Datelike, FixedOffset, NaiveDate, TimeZone, Timelike, Utc};

    #[test]
    fn an_instant_whose_zone_shows_a_day_past_the_last_date_still_has_its_parts() {
        let last = NaiveDate::from_ymd_opt(262_142, 12, 31).expect("the last date");
        let late = Utc.from_utc_datetime(&last.and_hms_opt(23, 30, 0).expect("a time of day"));
        let east =
            late.with_timezone(&FixedOffset::east_opt(3_600).expect("an offset under a day"));

        assert_eq!((east.year(), east.month(), east.day(), east.ordinal()), (262_143, 1, 1, 1));
        assert_eq!((east.hour(), east.minute(), east.time().second()), (0, 30, 0));
        assert_eq!(
            east.weekday().num_days_from_monday(),
            (last.weekday().num_days_from_monday() + 1) % 7,
            "the day after the last date"
        );
        assert_eq!(
            (east.quarter(), east.iso_week().week() >= 52 || east.iso_week().week() == 1),
            (1, true)
        );
    }

    #[test]
    fn an_instant_whose_zone_shows_a_day_before_the_first_date_still_has_its_parts() {
        let first = NaiveDate::from_ymd_opt(-262_143, 1, 1).expect("the first date");
        let early = Utc.from_utc_datetime(&first.and_hms_opt(0, 30, 0).expect("a time of day"));
        let west =
            early.with_timezone(&FixedOffset::west_opt(3_600).expect("an offset under a day"));

        assert_eq!((west.year(), west.month(), west.day()), (-262_144, 12, 31));
        assert_eq!(
            (west.hour(), west.minute(), west.num_seconds_from_midnight()),
            (23, 30, 84_600)
        );
        assert_eq!(
            (west.weekday().num_days_from_monday() + 1) % 7,
            first.weekday().num_days_from_monday(),
            "the day before the first date"
        );
    }
}

mod text {
    use teseladb_columns::time::{DateTime, Datelike, NaiveDate, ParseError, Timelike};

    /// A date known when the program is built.
    const TURN_OF_THE_CENTURY: NaiveDate = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
    const DAYS_TO_THE_TURN: i64 = TURN_OF_THE_CENTURY
        .signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1).unwrap())
        .num_days();

    fn read(text: &str) -> Result<(i64, u32, i32), ParseError> {
        DateTime::parse_from_rfc3339(text).map(|instant| {
            (
                instant.timestamp(),
                instant.timestamp_subsec_nanos(),
                instant.offset().local_minus_utc(),
            )
        })
    }

    #[test]
    fn a_date_is_built_and_measured_before_the_program_runs() {
        assert_eq!(DAYS_TO_THE_TURN, 10_957);
        assert_eq!(TURN_OF_THE_CENTURY.to_epoch_days(), 10_957);
    }

    #[test]
    fn an_instant_is_read_with_its_zone_written_as_a_letter_or_as_an_offset() {
        assert_eq!(read("1970-01-01T00:00:00Z"), Ok((0, 0, 0)));
        assert_eq!(read("2010-04-01T04:00:20Z"), Ok((1_270_094_420, 0, 0)));
        assert_eq!(read("1960-01-30T04:23:20z"), Ok((-313_097_800, 0, 0)));
        assert_eq!(read("2024-02-29t12:00:00+02:00"), Ok((1_709_200_800, 0, 7_200)));
        assert_eq!(read("2024-02-29 12:00:00-05:30"), Ok((1_709_227_800, 0, -19_800)));
        // The minus sign of the typographers is read as the hyphen is.
        assert_eq!(read("2024-02-29 12:00:00\u{2212}05:30"), Ok((1_709_227_800, 0, -19_800)));
    }

    #[test]
    fn the_fraction_of_a_second_is_read_to_the_nanosecond_and_no_further() {
        assert_eq!(read("1970-01-01T00:00:01.5Z"), Ok((1, 500_000_000, 0)));
        assert_eq!(read("1970-01-01T00:00:01.000000001Z"), Ok((1, 1, 0)));
        assert_eq!(read("1970-01-01T00:00:01.1234567899999Z"), Ok((1, 123_456_789, 0)));
    }

    #[test]
    fn a_leap_second_is_read_as_the_last_second_with_a_second_more_of_nanoseconds() {
        let instant =
            DateTime::parse_from_rfc3339("2016-12-31T23:59:60.25Z").expect("a leap second");
        assert_eq!((instant.second(), instant.nanosecond()), (59, 1_250_000_000));
        assert_eq!((instant.year(), instant.month(), instant.day()), (2016, 12, 31));
        // Any minute may be written with a second 60: it stays in the second 59, with a whole second of nanoseconds.
        assert_eq!(read("2016-12-31T23:58:60Z"), Ok((1_483_228_739, 1_000_000_000, 0)));
    }

    #[test]
    fn a_text_that_is_not_an_instant_says_why() {
        assert_eq!(read("1970-01-01T00:00:0"), Err(ParseError::TooShort));
        assert_eq!(read("1970-01-01T00:00:00"), Err(ParseError::TooShort));
        assert_eq!(read("1970-01-01T00:00:00+02"), Err(ParseError::TooShort));
        assert_eq!(read("1970-01-01T00:00:00+02:0"), Err(ParseError::TooShort));
        assert_eq!(read("1970-01-01T00:00:00."), Err(ParseError::TooShort));
        assert_eq!(read("1970-01-01T00:00:00Z "), Err(ParseError::TooLong));
        assert_eq!(read("1970-01-01T00:00:00+02:000"), Err(ParseError::TooLong));
        assert_eq!(read("1970/01/01T00:00:00Z"), Err(ParseError::Invalid));
        assert_eq!(read("1970-01-01X00:00:00Z"), Err(ParseError::Invalid));
        assert_eq!(read("197a-01-01T00:00:00Z"), Err(ParseError::Invalid));
        assert_eq!(read("1970-01-01T00:00:00.xZ"), Err(ParseError::Invalid));
        assert_eq!(read("1970-01-01T00:00:00*02:00"), Err(ParseError::Invalid));
        assert_eq!(read("1970-01-01T00:00:00+0200"), Err(ParseError::Invalid));
        assert_eq!(read("1970-02-30T00:00:00Z"), Err(ParseError::OutOfRange));
        assert_eq!(read("1970-13-01X00:00:00Z"), Err(ParseError::OutOfRange));
        assert_eq!(read("1970-01-01T24:00:00Z"), Err(ParseError::OutOfRange));
        assert_eq!(read("1970-01-01T00:00:00+02:60"), Err(ParseError::OutOfRange));
        assert_eq!(read("1970-01-01T00:00:00+24:00"), Err(ParseError::OutOfRange));
        assert_eq!(ParseError::TooLong.to_string(), "trailing input");
    }

    #[test]
    fn a_date_with_a_time_has_the_time_of_its_clock() {
        let moment = TURN_OF_THE_CENTURY.and_hms_nano_opt(13, 14, 15, 16).expect("a time of day");
        assert_eq!(
            (moment.hour(), moment.minute(), moment.second(), moment.nanosecond()),
            (13, 14, 15, 16)
        );
        assert_eq!(moment.num_seconds_from_midnight(), 47_655);
    }
}

mod patterns {
    use teseladb_columns::time::format::{Fixed, Item, Numeric, Pad, Parsed, StrftimeItems, parse};
    use teseladb_columns::time::{
        DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, ParseError, SecondsFormat,
        TimeZone, Utc,
    };

    /// Half a minute past midnight of the 8th of July of 2001, in a leap second, nine and a half hours east.
    fn sample() -> DateTime<FixedOffset> {
        let local = NaiveDate::from_ymd_opt(2001, 7, 8)
            .and_then(|date| date.and_hms_nano_opt(0, 34, 59, 1_026_490_000))
            .expect("a leap second");
        let zone = FixedOffset::east_opt(9 * 3_600 + 1_800).expect("an offset under a day");
        zone.from_local_datetime(&local).single().expect("a fixed offset has every local time once")
    }

    fn leap_day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2024, 2, 29).expect("a leap day")
    }

    #[test]
    fn a_pattern_is_cut_into_its_items() {
        let items: Vec<Item<'_>> = StrftimeItems::new("%Y-%m %e\t%-H%.3f%:z").collect();
        let expected = [
            Item::Numeric(Numeric::Year, Pad::Zero),
            Item::Literal("-"),
            Item::Numeric(Numeric::Month, Pad::Zero),
            Item::Space(" "),
            Item::Numeric(Numeric::Day, Pad::Space),
            Item::Space("\t"),
            Item::Numeric(Numeric::Hour, Pad::None),
            Item::Fixed(Fixed::Nanosecond3),
            Item::Fixed(Fixed::TimezoneOffsetColon),
        ];
        assert_eq!(items, expected);
        assert_eq!(StrftimeItems::new("%T").count(), 5);
        assert_eq!(
            StrftimeItems::new("100%%").collect::<Vec<_>>(),
            [Item::Literal("100"), Item::Literal("%")]
        );
    }

    #[test]
    fn a_pattern_with_a_specifier_there_is_not_is_refused() {
        for pattern in ["%Q", "%", "%-b", "%-T", "%.4f", "%:y", "%#d", "%4f"] {
            assert!(StrftimeItems::new(pattern).any(|item| item == Item::Error), "{pattern}");
            assert_eq!(
                StrftimeItems::new(pattern).parse(),
                Err(ParseError::BadFormat),
                "{pattern}"
            );
        }
        assert_eq!(StrftimeItems::new("%F %T").parse().map(|items| items.len()), Ok(11));
    }

    #[test]
    fn every_date_specifier_writes_its_part() {
        let cases = [
            ("%Y %C %y %q %m %b %B %h", "2001 20 01 3 07 Jul July Jul"),
            ("%d|%e|%a|%A|%w|%u", "08| 8|Sun|Sunday|0|7"),
            ("%U %W %G %g %V %j", "27 27 2001 01 27 189"),
            ("%D %x %F %v", "07/08/01 07/08/01 2001-07-08  8-Jul-2001"),
        ];
        for (pattern, expected) in cases {
            assert_eq!(sample().format(pattern).to_string(), expected, "{pattern}");
        }
    }

    #[test]
    fn every_time_specifier_writes_its_part() {
        let cases = [
            ("%H|%k|%I|%l|%P|%p|%M|%S", "00| 0|12|12|am|AM|34|60"),
            (
                "%f %.f %.3f %.6f %.9f %3f %6f %9f",
                "026490000 .026490 .026 .026490 .026490000 026 026490 026490000",
            ),
            ("%R %T %X %r", "00:34 00:34:60 00:34:60 12:34:60 AM"),
            ("%Z %z %:z %::z %:::z", "+09:30 +0930 +09:30 +09:30:00 +09"),
            ("%c", "Sun Jul  8 00:34:60 2001"),
            ("%+", "2001-07-08T00:34:60.026490+09:30"),
            ("%s%t%n%%", "994518299\t\n%"),
        ];
        for (pattern, expected) in cases {
            assert_eq!(sample().format(pattern).to_string(), expected, "{pattern}");
        }
    }

    #[test]
    fn the_padding_of_a_number_can_be_changed() {
        let date = NaiveDate::from_ymd_opt(987, 1, 5).expect("a date");
        assert_eq!(date.format("%Y|%-Y|%_Y").to_string(), "0987|987| 987");
        assert_eq!(date.format("%d|%-d|%_d|%0e").to_string(), "05|5| 5|05");
        assert_eq!(date.format("%j|%-j|%_j").to_string(), "005|5|  5");
        let far = NaiveDate::from_ymd_opt(12_345, 1, 5).expect("a date");
        let before = NaiveDate::from_ymd_opt(-45, 1, 5).expect("a date");
        assert_eq!(
            (far.format("%Y").to_string(), before.format("%Y").to_string()),
            ("+12345".into(), "-0045".into())
        );
    }

    #[test]
    fn the_weeks_of_a_date_are_counted_three_ways() {
        assert_eq!(
            leap_day().format("%U %W %V %G %g %u %w %j %q").to_string(),
            "08 09 09 2024 24 4 4 060 1"
        );
        let new_year = NaiveDate::from_ymd_opt(2021, 1, 1).expect("a date");
        assert_eq!(new_year.format("%U %W %V %G").to_string(), "00 00 53 2020");
    }

    #[test]
    fn a_part_the_value_does_not_have_cannot_be_written() {
        use std::fmt::Write as _;
        let mut text = String::new();
        assert!(write!(text, "{}", leap_day().format("%H")).is_err());
        assert!(
            write!(text, "{}", NaiveTime::from_hms_opt(1, 2, 3).expect("a time").format("%Y"))
                .is_err()
        );
        assert!(
            write!(text, "{}", leap_day().and_hms_opt(1, 2, 3).expect("a time").format("%z"))
                .is_err()
        );
        assert!(write!(text, "{}", leap_day().format("%Q")).is_err());
        assert_eq!(format!("{:>12}|", leap_day().format("%d/%m")), "       29/02|");
    }

    #[test]
    fn an_instant_is_written_as_the_internet_does_with_the_fraction_asked_for() {
        let instant =
            Utc.from_utc_datetime(&leap_day().and_hms_milli_opt(1, 2, 3, 40).expect("a time"));
        assert_eq!(instant.to_rfc3339_opts(SecondsFormat::Secs, true), "2024-02-29T01:02:03Z");
        assert_eq!(
            instant.to_rfc3339_opts(SecondsFormat::Millis, false),
            "2024-02-29T01:02:03.040+00:00"
        );
        assert_eq!(
            instant.to_rfc3339_opts(SecondsFormat::Micros, true),
            "2024-02-29T01:02:03.040000Z"
        );
        assert_eq!(
            instant.to_rfc3339_opts(SecondsFormat::Nanos, true),
            "2024-02-29T01:02:03.040000000Z"
        );
        assert_eq!(
            instant.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            "2024-02-29T01:02:03.040Z"
        );
        assert_eq!(
            sample().to_rfc3339_opts(SecondsFormat::AutoSi, true),
            "2001-07-08T00:34:60.026490+09:30"
        );
    }

    #[test]
    fn a_date_is_read_by_its_pattern_from_any_fields_that_fix_it() {
        let read = NaiveDate::parse_from_str;
        assert_eq!(read("2024-02-29", "%Y-%m-%d"), Ok(leap_day()));
        assert_eq!(read("Thu, 29 Feb 2024", "%a, %d %b %Y"), Ok(leap_day()));
        assert_eq!(read("thursday 29 february 24", "%A %d %B %y"), Ok(leap_day()));
        assert_eq!(read("2024 060", "%Y %j"), Ok(leap_day()));
        assert_eq!(read("2024-W09-4", "%G-W%V-%u"), Ok(leap_day()));
        assert_eq!(read("2024 08 Thu", "%Y %U %a"), Ok(leap_day()));
        assert_eq!(read("2024 09 4", "%Y %W %w"), Ok(leap_day()));
        assert_eq!(read("20 24 2 29", "%C %y %m %d"), Ok(leap_day()));
        assert_eq!(
            read("+12345-01-05", "%Y-%m-%d"),
            NaiveDate::from_ymd_opt(12_345, 1, 5).ok_or(ParseError::Invalid)
        );
        assert_eq!(
            read("69-01-05", "%y-%m-%d"),
            NaiveDate::from_ymd_opt(2069, 1, 5).ok_or(ParseError::Invalid)
        );
        assert_eq!(
            read("70-01-05", "%y-%m-%d"),
            NaiveDate::from_ymd_opt(1970, 1, 5).ok_or(ParseError::Invalid)
        );
    }

    #[test]
    fn a_text_that_does_not_fit_its_pattern_says_why() {
        let read = NaiveDate::parse_from_str;
        assert_eq!(read("2023-02-29", "%Y-%m-%d"), Err(ParseError::OutOfRange));
        assert_eq!(read("2024-13-01", "%Y-%m-%d"), Err(ParseError::OutOfRange));
        assert_eq!(read("2024-02-29x", "%Y-%m-%d"), Err(ParseError::TooLong));
        assert_eq!(read("2024-02", "%Y-%m-%d"), Err(ParseError::TooShort));
        assert_eq!(read("2024-02", "%Y-%m"), Err(ParseError::NotEnough));
        assert_eq!(read("2024-02-29 Fri", "%Y-%m-%d %a"), Err(ParseError::Impossible));
        assert_eq!(read("2024-02-29 3", "%Y-%m-%d %q"), Err(ParseError::Impossible));
        assert_eq!(read("2024x02", "%Y-%m"), Err(ParseError::Invalid));
        assert_eq!(read("12345-01-05", "%Y-%m-%d"), Err(ParseError::Invalid));
        assert_eq!(read("2024", "%Q"), Err(ParseError::BadFormat));
        assert_eq!(
            ParseError::NotEnough.to_string(),
            "input is not enough for unique date and time"
        );
    }

    #[test]
    fn fields_that_fix_a_date_must_agree_with_every_other_field_read() {
        let read = NaiveDate::parse_from_str;
        assert_eq!(read("2024-02-29 2024", "%Y-%m-%d %G"), Ok(leap_day()));
        // An ISO year, a month or a century that another field contradicts.
        assert_eq!(read("2024-02-29 2020", "%Y-%m-%d %G"), Err(ParseError::Impossible));
        assert_eq!(read("2024 08 Thu 05", "%Y %U %a %m"), Err(ParseError::Impossible));
        assert_eq!(read("2024 09 4 2020", "%Y %W %w %G"), Err(ParseError::Impossible));
        assert_eq!(read("19 2024-02-29", "%C %Y-%m-%d"), Err(ParseError::Impossible));
        // A week past the last of its ISO year.
        assert!(read("2024 54 1", "%G %V %u").is_err());
    }

    #[test]
    fn a_time_and_a_date_with_a_time_are_read_by_their_patterns() {
        let time = |hour, minute, second, nano| {
            NaiveTime::from_hms_nano_opt(hour, minute, second, nano).ok_or(ParseError::Invalid)
        };
        assert_eq!(NaiveTime::parse_from_str("07:15", "%H:%M"), time(7, 15, 0, 0));
        assert_eq!(
            NaiveTime::parse_from_str("11:59:60 pm", "%I:%M:%S %P"),
            time(23, 59, 59, 1_000_000_000)
        );
        // `%r` ends in the half of the day, which a fraction is not.
        assert_eq!(
            NaiveTime::parse_from_str("12:05:09.25 AM", "%r%.f").err(),
            Some(ParseError::Invalid)
        );
        assert_eq!(
            NaiveTime::parse_from_str("12:05:09.25 AM", "%I:%M:%S%.f %p"),
            time(0, 5, 9, 250_000_000)
        );
        assert_eq!(NaiveTime::parse_from_str("7", "%H"), Err(ParseError::NotEnough));
        assert_eq!(NaiveTime::parse_from_str("07:15 .5", "%H:%M %.f"), Err(ParseError::NotEnough));
        let moment =
            leap_day().and_hms_nano_opt(12, 30, 45, 500_000_000).ok_or(ParseError::Invalid);
        assert_eq!(
            NaiveDateTime::parse_from_str("2024-02-29T12:30:45.5", "%Y-%m-%dT%H:%M:%S%.f"),
            moment
        );
        assert_eq!(NaiveDateTime::parse_from_str("2024-02-29 12:30:45500", "%F %T%3f"), moment);
    }

    #[test]
    fn an_instant_is_read_with_its_offset_or_from_its_count_of_seconds() {
        let read = |text, pattern| {
            DateTime::parse_from_str(text, pattern)
                .map(|instant| (instant.timestamp(), instant.offset().local_minus_utc()))
        };
        assert_eq!(
            read("2024-02-29 12:30:45 +0200", "%Y-%m-%d %H:%M:%S %z"),
            Ok((1_709_202_645, 7_200))
        );
        assert_eq!(read("2024-02-29 12:30:45 -02:00", "%F %T %:z"), Ok((1_709_217_045, -7_200)));
        assert_eq!(read("2024-02-29T10:30:45Z", "%+"), Ok((1_709_202_645, 0)));
        assert_eq!(read("2024-02-29 10:30:45 utc", "%+"), Ok((1_709_202_645, 0)));
        assert_eq!(read("1709202645", "%s"), Ok((1_709_202_645, 0)));
        assert_eq!(read("2024-02-29 12:30:45 +02", "%F %T %#z"), Ok((1_709_202_645, 7_200)));
        assert_eq!(read("2024-02-29 12:30:45", "%F %T"), Err(ParseError::NotEnough));
        assert_eq!(read("2024-02-29 12:30:45 CET", "%F %T %Z"), Err(ParseError::NotEnough));
        assert_eq!(read("1709202645 2024-03-01", "%s %F"), Err(ParseError::Impossible));
    }

    #[test]
    fn what_was_read_becomes_an_instant_of_a_zone() {
        let mut parsed = Parsed::new();
        parse(&mut parsed, "2024-02-29 12:00:00", StrftimeItems::new("%Y-%m-%d %H:%M:%S"))
            .expect("the pattern fits");
        let east = FixedOffset::east_opt(3_600).expect("an offset under a day");

        assert_eq!(
            parsed.to_datetime_with_timezone(&east).map(|instant| instant.timestamp()),
            Ok(1_709_204_400)
        );
        assert_eq!(
            parsed.to_datetime_with_timezone(&Utc).map(|instant| instant.timestamp()),
            Ok(1_709_208_000)
        );
        assert_eq!(parsed.to_datetime().err(), Some(ParseError::NotEnough));
        assert_eq!(parsed.to_naive_date(), Ok(leap_day()));
        assert_eq!(
            parsed.to_naive_time(),
            NaiveTime::from_hms_opt(12, 0, 0).ok_or(ParseError::Invalid)
        );

        let mut with_offset = Parsed::new();
        parse(&mut with_offset, "2024-02-29 12:00:00 +02:00", StrftimeItems::new("%F %T %:z"))
            .expect("the pattern fits");
        assert_eq!(
            with_offset.to_datetime_with_timezone(&east).err(),
            Some(ParseError::Impossible)
        );
    }
}

mod durations_as_text {
    use teseladb_columns::time::{FixedOffset, NaiveDate, TimeDelta};

    #[test]
    fn a_duration_is_written_in_seconds_with_the_fraction_it_needs() {
        assert_eq!(TimeDelta::zero().to_string(), "P0D");
        assert_eq!(TimeDelta::seconds(90).to_string(), "PT90S");
        assert_eq!(TimeDelta::milliseconds(90_500).to_string(), "PT90.5S");
        assert_eq!(TimeDelta::nanoseconds(1).to_string(), "PT0.000000001S");
        assert_eq!(TimeDelta::microseconds(-1_250_000).to_string(), "-PT1.25S");
        assert_eq!(TimeDelta::days(-2).to_string(), "-PT172800S");
    }

    #[test]
    fn a_duration_and_an_offset_are_taken_from_a_date_with_a_time() {
        let noon = NaiveDate::from_ymd_opt(2024, 3, 1)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .expect("a time");
        let east = FixedOffset::east_opt(5 * 3_600 + 1_800).expect("an offset under a day");

        assert_eq!((noon - TimeDelta::hours(36)).to_string(), "2024-02-29 00:00:00");
        assert_eq!((noon - east).to_string(), "2024-03-01 06:30:00");
    }

    #[test]
    fn an_offset_is_added_to_and_taken_from_a_date_with_a_time_unless_the_date_leaves_its_bounds() {
        let noon = NaiveDate::from_ymd_opt(2024, 3, 1)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .expect("a time");
        let east = FixedOffset::east_opt(5 * 3_600 + 1_800).expect("an offset under a day");
        let west = FixedOffset::west_opt(13 * 3_600).expect("an offset under a day");

        assert_eq!(noon.checked_sub_offset(east), Some(noon - east));
        assert_eq!(
            noon.checked_add_offset(east).map(|shifted| shifted.to_string()),
            Some("2024-03-01 17:30:00".into())
        );
        assert_eq!(
            noon.checked_add_offset(west).map(|shifted| shifted.to_string()),
            Some("2024-02-29 23:00:00".into())
        );
        assert_eq!(
            noon.checked_sub_offset(west).map(|shifted| shifted.to_string()),
            Some("2024-03-02 01:00:00".into())
        );
        let first = NaiveDate::MIN.and_hms_opt(1, 0, 0).expect("a time");
        let last = NaiveDate::MAX.and_hms_opt(23, 0, 0).expect("a time");
        assert_eq!((first.checked_sub_offset(east), last.checked_add_offset(east)), (None, None));
        assert!(
            first.checked_add_offset(east).is_some() && last.checked_sub_offset(east).is_some()
        );
    }
}

mod instants_at_the_bounds {
    use teseladb_columns::time::{
        Datelike, FixedOffset, NaiveDate, NaiveDateTime, TimeDelta, TimeZone, Timelike,
    };

    fn zone(hours: i32) -> FixedOffset {
        FixedOffset::east_opt(hours * 3_600).expect("under a day")
    }

    #[test]
    fn the_local_time_of_an_instant_on_the_first_or_last_date_is_read_a_day_past_them() {
        // East of UTC the last instant's local time is on the day after the last date; west of it the first
        // instant's is on the day before the first. Each is read, as the reference reads it, without a panic.
        let last = zone(14).from_utc_datetime(&NaiveDateTime::MAX);
        let local = last.naive_local();
        assert!(local > NaiveDateTime::MAX);
        assert_eq!((local.hour(), local.minute()), (13, 59));
        assert_eq!(last.date_naive().year(), NaiveDate::MAX.year() + 1);
        let first = zone(-14).from_utc_datetime(&NaiveDateTime::MIN);
        let local = first.naive_local();
        assert!(local < NaiveDateTime::MIN);
        assert_eq!(local.hour(), 10);
        assert_eq!(first.year(), NaiveDate::MIN.year() - 1);
        // Their text is written too.
        assert!(!format!("{last} {first:?}").is_empty());
    }

    #[test]
    fn a_change_past_the_bounds_is_none_with_the_checked_forms() {
        let day = TimeDelta::try_days(1).expect("a day");
        assert_eq!(NaiveDateTime::MAX.checked_add_signed(day), None);
        assert_eq!(NaiveDateTime::MIN.checked_sub_signed(day), None);
        assert_eq!(NaiveDateTime::MAX.checked_sub_offset(zone(-1)), None);
        assert_eq!(NaiveDateTime::MIN.checked_sub_offset(zone(1)), None);
        let last = zone(5).from_utc_datetime(&NaiveDateTime::MAX);
        assert_eq!(last.checked_add_signed(day), None);
        let first = zone(-5).from_utc_datetime(&NaiveDateTime::MIN);
        assert_eq!(first.checked_sub_signed(day), None);
    }
}

mod local_times {
    use teseladb_columns::time::LocalResult;

    #[test]
    fn a_local_time_that_is_one_instant_gives_it() {
        assert_eq!(LocalResult::Single(7).unwrap(), 7);
    }

    #[test]
    #[should_panic(expected = "No such local time")]
    fn a_local_time_the_clocks_skipped_has_no_instant_to_give() {
        let _ = LocalResult::<i32>::None.unwrap();
    }

    #[test]
    #[should_panic(expected = "Ambiguous local time")]
    fn a_local_time_the_clocks_showed_twice_has_two() {
        let _ = LocalResult::Ambiguous(1, 2).unwrap();
    }
}
