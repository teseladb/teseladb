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
