// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Timezone for timestamp arrays
//!
//! A zone is a fixed offset or a zone of the node's database (`teseladb-tz`).

use crate::schema::ArrowError;
use crate::time::{DateTime, FixedOffset, NaiveDateTime};
pub use private::{Tz, TzOffset};

/// Parses a fixed offset of the form "+09:00", "-09" or "+0930"
fn parse_fixed_offset(tz: &str) -> Option<FixedOffset> {
    let bytes = tz.as_bytes();

    let mut values = match bytes.len() {
        // [+-]XX:XX
        6 if bytes[3] == b':' => [bytes[1], bytes[2], bytes[4], bytes[5]],
        // [+-]XXXX
        5 => [bytes[1], bytes[2], bytes[3], bytes[4]],
        // [+-]XX
        3 => [bytes[1], bytes[2], b'0', b'0'],
        _ => return None,
    };
    values.iter_mut().for_each(|x| *x = x.wrapping_sub(b'0'));
    if values.iter().any(|x| *x > 9) {
        return None;
    }
    let secs =
        (values[0] * 10 + values[1]) as i32 * 60 * 60 + (values[2] * 10 + values[3]) as i32 * 60;

    match bytes[0] {
        b'+' => FixedOffset::east_opt(secs),
        b'-' => FixedOffset::west_opt(secs),
        _ => None,
    }
}

mod private {
    use super::*;
    use crate::time::{LocalResult, Offset, TimeDelta, TimeZone};
    use std::fmt::Display;
    use std::str::FromStr;
    use teseladb_tz::Zone;

    /// How far from a local time the offsets it may have are looked for: the clocks of a zone do not change
    /// twice within two days.
    const DAY: i64 = 86_400;

    /// An [`Offset`] for [`Tz`]
    #[derive(Debug, Copy, Clone)]
    pub struct TzOffset {
        tz: Tz,
        offset: FixedOffset,
    }

    impl std::fmt::Display for TzOffset {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.offset.fmt(f)
        }
    }

    impl Offset for TzOffset {
        fn fix(&self) -> FixedOffset {
            self.offset
        }
    }

    /// An Arrow [`TimeZone`]
    #[derive(Debug, Copy, Clone)]
    pub struct Tz(TzInner);

    #[derive(Debug, Copy, Clone)]
    enum TzInner {
        Timezone(Zone),
        Offset(FixedOffset),
    }

    impl FromStr for Tz {
        type Err = ArrowError;

        fn from_str(tz: &str) -> Result<Self, Self::Err> {
            match parse_fixed_offset(tz) {
                Some(offset) => Ok(Self(TzInner::Offset(offset))),
                None => Ok(Self(TzInner::Timezone(Zone::named(tz).ok_or_else(|| {
                    ArrowError::ParseError(format!(
                        "Invalid timezone \"{tz}\": failed to parse timezone"
                    ))
                })?))),
            }
        }
    }

    impl Display for Tz {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.0 {
                TzInner::Timezone(zone) => f.write_str(zone.name()),
                TzInner::Offset(offset) => offset.fmt(f),
            }
        }
    }

    /// The seconds from 1970 a date and time is, read as UTC.
    fn seconds(datetime: &NaiveDateTime) -> i64 {
        datetime.and_utc().timestamp()
    }

    /// The offset of a zone of the database as a fixed one: every offset of the database is under a day.
    fn fixed(seconds: i32) -> FixedOffset {
        FixedOffset::east_opt(seconds).expect("the offset of a zone is under a day")
    }

    impl Tz {
        fn with(&self, offset: FixedOffset) -> TzOffset {
            TzOffset { tz: *self, offset }
        }

        /// The offsets a local time may have in a zone of the database, the one of the earlier instant first: an
        /// offset is one of them when the zone has it at the instant it gives.
        fn local_offsets(zone: Zone, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let local = seconds(local);
            let (before, after) = (zone.at(local - DAY).offset, zone.at(local + DAY).offset);
            let holds = |offset: i32| zone.at(local - i64::from(offset)).offset == offset;
            match (holds(before), holds(after)) {
                (false, false) => LocalResult::None,
                (true, true) if before == after => LocalResult::Single(fixed(before)),
                // The instant read with the larger offset is the earlier one.
                (true, true) => {
                    LocalResult::Ambiguous(fixed(before.max(after)), fixed(before.min(after)))
                }
                (true, false) => LocalResult::Single(fixed(before)),
                (false, true) => LocalResult::Single(fixed(after)),
            }
        }
    }

    impl TimeZone for Tz {
        type Offset = TzOffset;

        fn from_offset(offset: &Self::Offset) -> Self {
            offset.tz
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset> {
            match self.0 {
                TzInner::Timezone(zone) => {
                    Self::local_offsets(zone, local).map(|offset| self.with(offset))
                }
                TzInner::Offset(offset) => LocalResult::Single(self.with(offset)),
            }
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset {
            match self.0 {
                TzInner::Timezone(zone) => self.with(fixed(zone.at(seconds(utc)).offset)),
                TzInner::Offset(offset) => self.with(offset),
            }
        }
    }

    #[inline]
    pub(super) fn new_gap_info(local: &NaiveDateTime, tz: &Tz) -> Option<GapInfo> {
        let TzInner::Timezone(zone) = tz.0 else {
            return None;
        };
        if !matches!(Tz::local_offsets(zone, local), LocalResult::None) {
            return None;
        }
        // The clocks skipped the local time: read with the offset after the change it is an instant before the
        // change, and with the offset before it, one after. The change is the first instant between the two at
        // which the zone no longer has the offset of before.
        let wall = seconds(local);
        let (before, after) = (zone.at(wall - DAY).offset, zone.at(wall + DAY).offset);
        let (mut still_before, mut changed) = (wall - i64::from(after), wall - i64::from(before));
        while changed - still_before > 1 {
            let middle = still_before + (changed - still_before) / 2;
            if zone.at(middle).offset == before {
                still_before = middle;
            } else {
                changed = middle;
            }
        }
        let change = DateTime::from_timestamp(changed, 0)?;
        let begin = change.naive_utc().checked_add_signed(TimeDelta::seconds(i64::from(before)))?;
        Some(GapInfo {
            begin: Some((begin, tz.with(fixed(before)))),
            end: Some(change.with_timezone(tz)),
        })
    }

    #[cfg(test)]
    #[cfg_attr(coverage, coverage(off))]
    mod tests {
        use super::*;
        use crate::time::{NaiveDate, Timelike, Utc};

        #[test]
        fn test_with_timezone() {
            let vals = [
                DateTime::from_timestamp_millis(37800000).unwrap(),
                DateTime::from_timestamp_millis(86339000).unwrap(),
            ];

            assert_eq!(10, vals[0].hour());
            assert_eq!(23, vals[1].hour());

            let tz: Tz = "America/Los_Angeles".parse().unwrap();

            assert_eq!(2, vals[0].with_timezone(&tz).hour());
            assert_eq!(15, vals[1].with_timezone(&tz).hour());
        }

        #[test]
        fn test_using_a_zone_of_the_database_and_utc_naive_date_time() {
            let sydney_tz = "Australia/Sydney".to_string();
            let tz: Tz = sydney_tz.parse().unwrap();
            let sydney_offset_without_dst = FixedOffset::east_opt(10 * 60 * 60).unwrap();
            let sydney_offset_with_dst = FixedOffset::east_opt(11 * 60 * 60).unwrap();
            // Daylight savings ends
            // When local daylight time was about to reach
            // Sunday, 4 April 2021, 3:00:00 am clocks were turned backward 1 hour to
            // Sunday, 4 April 2021, 2:00:00 am local standard time instead.

            // Daylight savings starts
            // When local standard time was about to reach
            // Sunday, 3 October 2021, 2:00:00 am clocks were turned forward 1 hour to
            // Sunday, 3 October 2021, 3:00:00 am local daylight time instead.

            // Sydney 2021-04-04T02:30:00+11:00 is 2021-04-03T15:30:00Z
            let utc_just_before_sydney_dst_ends = NaiveDate::from_ymd_opt(2021, 4, 3)
                .unwrap()
                .and_hms_nano_opt(15, 30, 0, 0)
                .unwrap();
            assert_eq!(
                tz.offset_from_utc_datetime(&utc_just_before_sydney_dst_ends).fix(),
                sydney_offset_with_dst
            );
            // Sydney 2021-04-04T02:30:00+10:00 is 2021-04-03T16:30:00Z
            let utc_just_after_sydney_dst_ends = NaiveDate::from_ymd_opt(2021, 4, 3)
                .unwrap()
                .and_hms_nano_opt(16, 30, 0, 0)
                .unwrap();
            assert_eq!(
                tz.offset_from_utc_datetime(&utc_just_after_sydney_dst_ends).fix(),
                sydney_offset_without_dst
            );
            // Sydney 2021-10-03T01:30:00+10:00 is 2021-10-02T15:30:00Z
            let utc_just_before_sydney_dst_starts = NaiveDate::from_ymd_opt(2021, 10, 2)
                .unwrap()
                .and_hms_nano_opt(15, 30, 0, 0)
                .unwrap();
            assert_eq!(
                tz.offset_from_utc_datetime(&utc_just_before_sydney_dst_starts).fix(),
                sydney_offset_without_dst
            );
            // Sydney 2021-04-04T03:30:00+11:00 is 2021-10-02T16:30:00Z
            let utc_just_after_sydney_dst_starts = NaiveDate::from_ymd_opt(2022, 10, 2)
                .unwrap()
                .and_hms_nano_opt(16, 30, 0, 0)
                .unwrap();
            assert_eq!(
                tz.offset_from_utc_datetime(&utc_just_after_sydney_dst_starts).fix(),
                sydney_offset_with_dst
            );
        }

        #[test]
        fn test_a_local_time_the_clocks_showed_twice_is_two_instants() {
            // Sydney went back from 03:00 to 02:00 on the 4th of April of 2021: 02:30 happened twice.
            let tz: Tz = "Australia/Sydney".parse().unwrap();
            let twice = tz.offset_from_local_datetime(&naive(2021, 4, 4, 2, 30));
            assert_eq!(
                twice.map(|offset| offset.fix()),
                LocalResult::Ambiguous(
                    FixedOffset::east_opt(11 * 60 * 60).unwrap(),
                    FixedOffset::east_opt(10 * 60 * 60).unwrap()
                )
            );
            let instants =
                tz.from_local_datetime(&naive(2021, 4, 4, 2, 30)).map(|instant| instant.to_utc());
            assert_eq!(instants.earliest(), Some(utc(2021, 4, 3, 15, 30)));
            assert_eq!(instants.latest(), Some(utc(2021, 4, 3, 16, 30)));
            // An hour before and an hour after it happened once, and so does a time far from any change.
            let once = |local: NaiveDateTime| {
                tz.from_local_datetime(&local).single().map(|instant| instant.to_utc())
            };
            assert_eq!(once(naive(2021, 4, 4, 1, 30)), Some(utc(2021, 4, 3, 14, 30)));
            assert_eq!(once(naive(2021, 4, 4, 3, 30)), Some(utc(2021, 4, 3, 17, 30)));
            assert_eq!(once(naive(2021, 7, 1, 12, 0)), Some(utc(2021, 7, 1, 2, 0)));
        }

        fn naive(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
            NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
        }

        fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> crate::time::DateTime<Utc> {
            naive(y, mo, d, h, mi).and_utc()
        }

        #[test]
        fn test_gap_info_not_in_gap() {
            let tz: Tz = "America/New_York".parse().unwrap();
            // Just before and at the end of the 2021 spring forward gap
            assert!(GapInfo::new(&naive(2021, 3, 14, 1, 59), &tz).is_none());
            assert!(GapInfo::new(&naive(2021, 3, 14, 3, 0), &tz).is_none());
            // Ambiguous time during the 2021 fall back overlap is not a gap
            assert!(GapInfo::new(&naive(2021, 11, 7, 1, 30), &tz).is_none());
        }

        #[test]
        fn test_gap_info_america_new_york() {
            // Clocks went forward from 2021-03-14T02:00:00-05:00 to 2021-03-14T03:00:00-04:00
            let tz: Tz = "America/New_York".parse().unwrap();
            for local in
                [naive(2021, 3, 14, 2, 0), naive(2021, 3, 14, 2, 30), naive(2021, 3, 14, 2, 59)]
            {
                assert!(tz.from_local_datetime(&local).single().is_none());

                let gap = GapInfo::new(&local, &tz).unwrap();
                let (begin, begin_offset) = gap.begin.unwrap();
                assert_eq!(begin, naive(2021, 3, 14, 2, 0));
                assert_eq!(begin_offset.fix(), FixedOffset::west_opt(5 * 60 * 60).unwrap());

                let end = gap.end.unwrap();
                assert_eq!(end.naive_local(), naive(2021, 3, 14, 3, 0));
                assert_eq!(end.offset().fix(), FixedOffset::west_opt(4 * 60 * 60).unwrap());
                assert_eq!(end, utc(2021, 3, 14, 7, 0));
                assert_eq!(end.timezone().to_string(), "America/New_York");
            }
        }

        #[test]
        fn test_gap_info_europe_london() {
            // Clocks went forward from 2021-03-28T01:00:00+00:00 to 2021-03-28T02:00:00+01:00
            let tz: Tz = "Europe/London".parse().unwrap();
            let gap = GapInfo::new(&naive(2021, 3, 28, 1, 30), &tz).unwrap();

            let (begin, begin_offset) = gap.begin.unwrap();
            assert_eq!(begin, naive(2021, 3, 28, 1, 0));
            assert_eq!(begin_offset.fix(), FixedOffset::east_opt(0).unwrap());

            let end = gap.end.unwrap();
            assert_eq!(end.naive_local(), naive(2021, 3, 28, 2, 0));
            assert_eq!(end.offset().fix(), FixedOffset::east_opt(60 * 60).unwrap());
            assert_eq!(end, utc(2021, 3, 28, 1, 0));
        }

        #[test]
        fn test_gap_info_australia_sydney() {
            // Clocks went forward from 2021-10-03T02:00:00+10:00 to 2021-10-03T03:00:00+11:00
            let tz: Tz = "Australia/Sydney".parse().unwrap();
            let gap = GapInfo::new(&naive(2021, 10, 3, 2, 30), &tz).unwrap();

            let (begin, begin_offset) = gap.begin.unwrap();
            assert_eq!(begin, naive(2021, 10, 3, 2, 0));
            assert_eq!(begin_offset.fix(), FixedOffset::east_opt(10 * 60 * 60).unwrap());

            let end = gap.end.unwrap();
            assert_eq!(end.naive_local(), naive(2021, 10, 3, 3, 0));
            assert_eq!(end.offset().fix(), FixedOffset::east_opt(11 * 60 * 60).unwrap());
            assert_eq!(end, utc(2021, 10, 2, 16, 0));
        }

        #[test]
        fn test_timezone_display() {
            let test_cases = ["UTC", "America/Los_Angeles", "-08:00", "+05:30"];
            for &case in &test_cases {
                let tz: Tz = case.parse().unwrap();
                assert_eq!(tz.to_string(), case);
                assert_eq!(
                    tz.offset_from_utc_datetime(&naive(2021, 1, 1, 0, 0)).to_string().len(),
                    6
                );
            }
        }
    }
}

/// Represents the information of a gap.
///
/// This returns useful information that can be used when converting a local [`NaiveDateTime`]
/// to a timezone-aware [`DateTime`] with [`crate::time::TimeZone::from_local_datetime`] and a gap
/// ([`crate::time::LocalResult::None`]) is found.
///
/// # Examples
///
/// In the `America/New_York` timezone the clocks went forward one hour at `2026-03-08T02:00:00`.
/// The local time `2026-03-08T01:30:00` exists, but `2026-03-08T02:30:00` falls in the gap and
/// does not.
///
/// ```
/// use teseladb_columns::array::timezone::{GapInfo, Tz};
/// use teseladb_columns::time::{FixedOffset, LocalResult, NaiveDate, Offset, TimeZone};
///
/// let tz: Tz = "America/New_York".parse().unwrap();
/// let expect_offset = FixedOffset::west_opt(5 * 3_600).unwrap();
/// let day = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
///
/// // A local time before the gap has a single offset, and is not in a gap.
/// let exists = day.and_hms_opt(1, 30, 0).unwrap();
/// let offset = tz.offset_from_local_datetime(&exists).single().unwrap();
/// assert_eq!(offset.fix(), expect_offset);
/// assert!(GapInfo::new(&exists, &tz).is_none());
///
/// // A local time inside the gap has no offset...
/// let not_exist = day.and_hms_opt(2, 30, 0).unwrap();
/// let offset = tz.offset_from_local_datetime(&not_exist);
/// assert!(matches!(offset, LocalResult::None));
///
/// // ...but `GapInfo` describes the gap it falls in.
/// let GapInfo { begin, end } = GapInfo::new(&not_exist, &tz).unwrap();
///
/// // The gap begins at 02:00 local time. The offset is the one in effect before the gap.
/// let (begin_datetime, begin_offset) = begin.unwrap();
/// assert_eq!(begin_datetime, day.and_hms_opt(2, 0, 0).unwrap());
/// assert_eq!(begin_offset.fix(), expect_offset);
///
/// // The gap ends at 03:00 local time, with the offset in effect after the gap.
/// let end = end.unwrap();
/// assert_eq!(end.naive_local(), day.and_hms_opt(3, 0, 0).unwrap());
/// assert_eq!(end.offset().fix(), FixedOffset::west_opt(4 * 3_600).unwrap());
/// ```
#[derive(Debug, Clone, Copy)]
pub struct GapInfo {
    /// When available it contains information about the beginning of the gap.
    ///
    /// The time represents the first instant in which the gap starts.
    /// This means that it is the first instant that when used with
    /// [`crate::time::TimeZone::from_local_datetime`] it will return
    /// [`crate::time::LocalResult::None`].
    ///
    /// The offset represents the offset of the first instant before the gap.
    pub begin: Option<(NaiveDateTime, TzOffset)>,

    /// When available it contains the first instant after the gap.
    pub end: Option<DateTime<Tz>>,
}

impl GapInfo {
    /// Return information about a gap.
    ///
    /// It returns `None` if `local` is not in a gap for the current timezone. Timezones
    /// that represent fixed offsets contain no gaps and therefore always return `None`.
    pub fn new(local: &NaiveDateTime, tz: &Tz) -> Option<Self> {
        private::new_gap_info(local, tz)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::time::{NaiveDate, Offset, TimeZone};

    #[test]
    fn test_with_offset() {
        let t = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();

        let tz: Tz = "-00:00".parse().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), 0);
        let tz: Tz = "+00:00".parse().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), 0);

        let tz: Tz = "-10:00".parse().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), -10 * 60 * 60);
        let tz: Tz = "+09:00".parse().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), 9 * 60 * 60);

        let tz = "+09".parse::<Tz>().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), 9 * 60 * 60);

        let tz = "+0900".parse::<Tz>().unwrap();
        assert_eq!(tz.offset_from_utc_datetime(&t).fix().local_minus_utc(), 9 * 60 * 60);
        assert_eq!(
            tz.offset_from_local_datetime(&t).single().map(|offset| offset.fix().local_minus_utc()),
            Some(9 * 60 * 60)
        );

        let err = "+9:00".parse::<Tz>().unwrap_err().to_string();
        assert!(err.contains("Invalid timezone"), "{}", err);
    }

    #[test]
    fn test_gap_info_fixed_offset() {
        let times = [
            NaiveDate::from_ymd_opt(2000, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap(),
            // Times that are in a DST gap for some named timezones
            NaiveDate::from_ymd_opt(2021, 3, 14).unwrap().and_hms_opt(2, 30, 0).unwrap(),
            NaiveDate::from_ymd_opt(2021, 3, 28).unwrap().and_hms_opt(1, 30, 0).unwrap(),
        ];

        for tz in ["+00:00", "-05:00", "+01:00", "+09:30"] {
            let tz: Tz = tz.parse().unwrap();
            for t in &times {
                assert!(GapInfo::new(t, &tz).is_none(), "{tz:?} {t}");
            }
        }
    }
}
