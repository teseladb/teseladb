//! Translated from timezone/localtime.c and timezone/pgtz.c of the reference (see NOTICE): when each zone changes its
//! distance to UTC. The history comes from `teseladb-tz`, and what follows it from the rule of each zone.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_tz::tzdata;

use super::{Tm, UNIX_EPOCH, days_in_month, is_julian, timestamp_out_of_range, unix_time};

const SECS_PER_DAY: i64 = 86_400;
const SECS_PER_HOUR: i32 = 3600;
/// The years after which the calendar repeats, and their seconds.
const REPEAT_YEARS: i64 = 400;
const REPEAT_SECS: i64 = 146_097 * SECS_PER_DAY;
/// The most changes a zone keeps.
const MAX_CHANGES: usize = 2000;
/// The longest name of a zone.
const MAX_NAME: usize = 255;
/// The rule of a zone with daylight saving time that does not say when.
const DEFAULT_RULE: &str = ",M3.2.0,M11.1.0";

/// The local time of a zone during some time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    /// The seconds east of UTC.
    pub east: i32,
    /// Whether it is daylight saving time.
    pub is_dst: bool,
    /// The abbreviation.
    pub name: Rc<str>,
}

/// A time zone.
#[derive(Debug, Default)]
pub struct Tz {
    name: String,
    /// The seconds from 1970 of each change, and the kind that starts there.
    changes: Vec<(i64, u8)>,
    kinds: Vec<Local>,
    /// The kind before the first change.
    first: usize,
    /// Whether what is before the first change repeats what is after it.
    goes_back: bool,
    /// Whether what is after the last change repeats what is before it.
    goes_ahead: bool,
}

/// The change after a moment: when, and the kind it starts.
type Change<'a> = Option<(i64, &'a Local)>;

impl Tz {
    /// The zone with a name in upper case, or with a rule.
    pub(super) fn named(name: &str) -> Option<Tz> {
        if name.len() > MAX_NAME {
            return None;
        }
        if name == "GMT" {
            let kind = Local { east: 0, is_dst: false, name: "GMT".into() };
            return Some(Tz { name: name.into(), kinds: vec![kind], ..Tz::default() });
        }
        let of_file = name.strip_prefix(':').unwrap_or(name);
        let found = tzdata::NAMES.iter().find(|(known, _)| known.eq_ignore_ascii_case(of_file));
        if let Some((known, at)) = found {
            return Some(Tz::from_data(known, &tzdata::ZONES[usize::from(*at)]));
        }
        Some(Tz { name: name.into(), ..Tz::parse(name)? })
    }

    fn from_data(name: &str, data: &teseladb_tz::ZoneData) -> Tz {
        let kind = |t: &teseladb_tz::LocalType| Local {
            east: t.offset,
            is_dst: t.dst,
            name: t.abbr.into(),
        };
        let changes = data.transitions.iter().copied().zip(data.indices.iter().copied());
        let mut zone = Tz {
            name: name.into(),
            changes: changes.collect(),
            kinds: data.types.iter().map(kind).collect(),
            ..Tz::default()
        };
        if let Some(rule) = Tz::parse(data.footer) {
            zone.extend(rule);
        }
        (zone.goes_back, zone.goes_ahead) = zone.repeats();
        zone
    }

    /// Whether the first change and the last one are again after or before all the years of the calendar.
    fn repeats(&self) -> (bool, bool) {
        let (Some(start), Some(end)) = (self.changes.first(), self.changes.last()) else {
            return (false, false);
        };
        let same = |a: &(i64, u8), b: &(i64, u8)| {
            a.0 - b.0 == REPEAT_SECS && self.kinds[usize::from(a.1)] == self.kinds[usize::from(b.1)]
        };
        let changes = &self.changes;
        (changes.iter().any(|c| same(c, start)), changes.iter().any(|c| same(end, c)))
    }

    /// Adds the changes of the rule of a zone to its history.
    fn extend(&mut self, rule: Tz) {
        while let [.., (_, a), (_, b)] = self.changes[..]
            && a == b
        {
            self.changes.pop();
        }
        let last = self.changes.last().map(|c| c.0);
        let first_kind = self.kinds.len() as u8;
        let more = rule.changes.iter().skip_while(|c| last.is_some_and(|last| c.0 <= last));
        let more = more.map(|(at, kind)| (*at, first_kind + kind));
        self.changes.extend(more.take(MAX_CHANGES - self.changes.len()));
        self.kinds.extend(rule.kinds);
    }

    /// A rule like the ones of the variable `TZ`.
    fn parse(text: &str) -> Option<Tz> {
        let (standard, rest) = zone_name(text)?;
        if rest.is_empty() {
            return None;
        }
        let (west, rest) = offset(rest)?;
        let kind = |west: i32, is_dst, name: &str| Local { east: -west, is_dst, name: name.into() };
        let mut zone = Tz { kinds: vec![kind(west, false, standard)], ..Tz::default() };
        if rest.is_empty() {
            return Some(zone);
        }
        let (summer, mut rest) = zone_name(rest)?;
        if summer.is_empty() {
            return None;
        }
        let mut dst_west = west - SECS_PER_HOUR;
        if !rest.is_empty() && !rest.starts_with([',', ';']) {
            (dst_west, rest) = offset(rest)?;
        }
        if rest.is_empty() {
            rest = DEFAULT_RULE;
        }
        let (start, rest) = Rule::parse(rest.strip_prefix([',', ';'])?)?;
        let (end, rest) = Rule::parse(rest.strip_prefix(',')?)?;
        if !rest.is_empty() {
            return None;
        }
        zone.kinds.push(kind(dst_west, true, summer));
        zone.add_years(&start, &end, (west, dst_west));
        Some(zone)
    }

    /// The changes of two rules, during all the years that fit.
    fn add_years(&mut self, start: &Rule, end: &Rule, (west, dst_west): (i32, i32)) {
        let first = 1970 - (REPEAT_YEARS / 2) as i32;
        let mut january = i64::from(super::julian_day(first, 1, 1) - UNIX_EPOCH) * SECS_PER_DAY;
        let mut year = first;
        let mut limit = first + REPEAT_YEARS as i32 + 1;
        while year < limit {
            let (on, off) = (start.seconds(year, west), end.seconds(year, dst_west));
            let length = i64::from(365 + days_in_month(year, 2) - 28) * SECS_PER_DAY;
            let is_reversed = off < on;
            let (one, two) = if is_reversed { (off, on) } else { (on, off) };
            if is_reversed || (one < two && two - one < length + i64::from(west - dst_west)) {
                if self.changes.len() > MAX_CHANGES - 2 {
                    break;
                }
                self.changes.push((january + one, u8::from(!is_reversed)));
                self.changes.push((january + two, u8::from(is_reversed)));
                limit = year + REPEAT_YEARS as i32 + 1;
            }
            january += length;
            year += 1;
        }
        if self.changes.is_empty() {
            // It is always daylight saving time.
            self.kinds.remove(0);
        } else if i64::from(year - first) > REPEAT_YEARS {
            (self.goes_back, self.goes_ahead) = (true, true);
        }
    }

    /// Its name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A moment that has the same local time as another one that is out of the changes, and the seconds between them.
    fn repeated(&self, at: i64) -> Option<(i64, i64)> {
        let (first, last) = match (self.changes.first(), self.changes.last()) {
            (Some(first), Some(last)) => (first.0, last.0),
            _ => return Some((at, 0)),
        };
        let shift = if self.goes_back && at < first {
            ((first - at - 1) / REPEAT_SECS + 1) * REPEAT_SECS
        } else if self.goes_ahead && at > last {
            -((at - last - 1) / REPEAT_SECS + 1) * REPEAT_SECS
        } else {
            return Some((at, 0));
        };
        let moved = at + shift;
        (first..=last).contains(&moved).then_some((moved, shift))
    }

    /// How many changes there are up to a moment.
    fn position(&self, at: i64) -> usize {
        self.changes.partition_point(|c| c.0 <= at)
    }

    fn kind_after(&self, changes: usize) -> &Local {
        let kind = changes.checked_sub(1).map_or(self.first, |at| usize::from(self.changes[at].1));
        &self.kinds[kind]
    }

    /// The local time at some seconds from 1970.
    pub fn at(&self, seconds: i64) -> Option<&Local> {
        Some(self.kind_after(self.position(self.repeated(seconds)?.0)))
    }

    /// The local time at some seconds from 1970 and the change that follows.
    fn next_change(&self, seconds: i64) -> Option<(&Local, Change<'_>)> {
        let (moved, shift) = self.repeated(seconds)?;
        let at = self.position(moved);
        let next = self.changes.get(at).map(|c| (c.0 - shift, &self.kinds[usize::from(c.1)]));
        Some((self.kind_after(at), next))
    }

    /// Whether an abbreviation in upper case is of this zone: its seconds east of UTC and whether it is daylight saving
    /// time, or `Some(None)` if they have not always been the same.
    pub(super) fn known(&self, word: &str) -> Option<Option<(i32, bool)>> {
        let mut found = self.kinds.iter().filter(|k| &*k.name == word).map(|k| (k.east, k.is_dst));
        let first = found.next()?;
        Some(found.all(|k| k == first).then_some(first))
    }

    /// What an abbreviation in upper case means at a moment: what it last meant, or what it will mean.
    pub(super) fn meaning(&self, word: &str, seconds: i64) -> Option<(i32, bool)> {
        let at = self.position(seconds);
        let kind = |c: &(i64, u8)| &self.kinds[usize::from(c.1)];
        let before = self.changes[..at].iter().rev().map(kind);
        let kinds =
            before.chain([&self.kinds[self.first]]).chain(self.changes[at..].iter().map(kind));
        kinds.into_iter().find(|k| &*k.name == word).map(|k| (k.east, k.is_dst))
    }

    /// Its abbreviations, each once.
    pub(super) fn abbreviations(&self) -> Vec<Rc<str>> {
        let mut names: Vec<Rc<str>> = vec![];
        for kind in &self.kinds {
            if !names.contains(&kind.name) {
                names.push(kind.name.clone());
            }
        }
        names
    }

    /// The seconds east of UTC of a zone that has always the same.
    pub fn only_offset(&self) -> Option<i32> {
        let east = self.kinds[0].east;
        self.kinds.iter().all(|k| k.east == east).then_some(east)
    }
}

/// The name of a zone at the start of a rule, which can be between angles.
fn zone_name(text: &str) -> Option<(&str, &str)> {
    if let Some(quoted) = text.strip_prefix('<') {
        return quoted.split_once('>');
    }
    let ends = |b: char| b.is_ascii_digit() || matches!(b, ',' | '-' | '+');
    Some(text.split_at(text.find(ends).unwrap_or(text.len())))
}

fn number(text: &str, min: i32, max: i32) -> Option<(i32, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let value = text[..digits].parse().ok().filter(|n| (min..=max).contains(n))?;
    Some((value, &text[digits..]))
}

/// Hours, minutes and seconds with a sign.
fn offset(text: &str) -> Option<(i32, &str)> {
    let is_negative = text.starts_with('-');
    let text = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (hours, mut rest) = number(text, 0, 24 * 7 - 1)?;
    let mut seconds = hours * SECS_PER_HOUR;
    if let Some(more) = rest.strip_prefix(':') {
        let (minutes, after) = number(more, 0, 59)?;
        (seconds, rest) = (seconds + minutes * 60, after);
        if let Some(more) = rest.strip_prefix(':') {
            let (last, after) = number(more, 0, 60)?;
            (seconds, rest) = (seconds + last, after);
        }
    }
    Some((if is_negative { -seconds } else { seconds }, rest))
}

/// The day of a rule.
enum Day {
    /// `J`: from 1 to 365, without counting the 29th of February.
    Julian(i32),
    /// From 0 to 365.
    OfYear(i32),
    /// `M`: the month, the week and the day of the week.
    OfWeek(i32, i32, i32),
}

/// When a change happens each year.
struct Rule {
    day: Day,
    time: i32,
}

impl Rule {
    fn parse(text: &str) -> Option<(Rule, &str)> {
        let (day, rest) = if let Some(text) = text.strip_prefix('J') {
            let (day, rest) = number(text, 1, 365)?;
            (Day::Julian(day), rest)
        } else if let Some(text) = text.strip_prefix('M') {
            let (month, rest) = number(text, 1, 12)?;
            let (week, rest) = number(rest.strip_prefix('.')?, 1, 5)?;
            let (day, rest) = number(rest.strip_prefix('.')?, 0, 6)?;
            (Day::OfWeek(month, week, day), rest)
        } else {
            let (day, rest) = number(text, 0, 365)?;
            (Day::OfYear(day), rest)
        };
        match rest.strip_prefix('/') {
            Some(text) => {
                let (time, rest) = offset(text)?;
                Some((Rule { day, time }, rest))
            }
            None => Some((Rule { day, time: 2 * SECS_PER_HOUR }, rest)),
        }
    }

    /// The seconds from the start of a year in UTC, in a zone with some seconds west of it.
    fn seconds(&self, year: i32, west: i32) -> i64 {
        let day = match self.day {
            Day::Julian(day) => day - 1 + i32::from(day >= 60 && days_in_month(year, 2) == 29),
            Day::OfYear(day) => day,
            Day::OfWeek(month, week, day) => {
                let first = super::julian_day(year, month, 1);
                let mut at = (day - super::weekday(first)).rem_euclid(7);
                for _ in 1..week {
                    if at + 7 >= days_in_month(year, month) {
                        break;
                    }
                    at += 7;
                }
                first + at - super::julian_day(year, 1, 1)
            }
        };
        i64::from(day) * SECS_PER_DAY + i64::from(self.time) + i64::from(west)
    }
}

/// The seconds west of UTC of a local time in a zone, and the seconds from 1970. An hour that does not exist or that is
/// twice is taken in standard time.
fn resolve(tm: &mut Tm, zone: &Tz) -> (i32, i64) {
    let whole = |tm: &Tm| {
        let day = i64::from(tm.julian_day() - UNIX_EPOCH);
        day * SECS_PER_DAY + tm.time().div_euclid(super::SECOND)
    };
    if !is_julian(tm.year, tm.month, tm.day) {
        tm.is_dst = Some(false);
        return (0, 0);
    }
    let local = whole(tm);
    let Some((before, change)) = zone.next_change(local - SECS_PER_DAY) else {
        tm.is_dst = Some(false);
        return (0, 0);
    };
    let kind = match change {
        None => before,
        Some((at, after)) => {
            let (one, two) = (local - i64::from(before.east), local - i64::from(after.east));
            let is_before = if one < at && two < at {
                true
            } else if one > at && two >= at {
                false
            } else {
                one > two
            };
            if is_before { before } else { after }
        }
    };
    tm.is_dst = Some(kind.is_dst);
    (-kind.east, local - i64::from(kind.east))
}

/// The seconds west of UTC of a local time in a zone.
pub fn zone_offset(tm: &mut Tm, zone: &Tz) -> i32 {
    resolve(tm, zone).0
}

/// The seconds west of UTC of an abbreviation of a zone at a local time.
pub fn abbreviation_offset(tm: &mut Tm, word: &str, zone: &Tz) -> i32 {
    let (west, at) = resolve(tm, zone);
    match zone.meaning(&word.to_ascii_uppercase(), at) {
        Some((east, is_dst)) => {
            tm.is_dst = Some(is_dst);
            -east
        }
        None => west,
    }
}

/// The seconds west of UTC of an abbreviation of a zone at a timestamp, and whether it is daylight saving time.
pub fn abbreviation_offset_at(timestamp: i64, word: &str, zone: &Tz) -> SqlResult<(i32, bool)> {
    let at = unix_time(timestamp);
    if let Some((east, is_dst)) = zone.meaning(&word.to_ascii_uppercase(), at) {
        return Ok((-east, is_dst));
    }
    let mut tm = Tm::at(timestamp, zone).ok_or_else(timestamp_out_of_range)?;
    let west = zone_offset(&mut tm, zone);
    Ok((west, tm.is_dst == Some(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(zone: &str, seconds: i64) -> (i32, bool, String) {
        let zone = Tz::named(zone).unwrap();
        let local = zone.at(seconds).unwrap();
        (local.east, local.is_dst, local.name.to_string())
    }

    #[test]
    fn a_zone_follows_its_rule_after_its_history() {
        assert_eq!(at("EUROPE/MADRID", 1_720_000_000), (7200, true, "CEST".into()));
        assert_eq!(at("EUROPE/MADRID", 253_400_000_000), (3600, false, "CET".into()));
        assert_eq!(at("EUROPE/MADRID", 9_000_000_000_000).0 % 3600, 0);
        assert_eq!(at("AMERICA/NEW_YORK", -5_000_000_000), (-17_762, false, "LMT".into()));
    }

    #[test]
    fn a_rule_is_a_zone() {
        assert_eq!(at("<+03:30>-03:30", 0), (12_600, false, "+03:30".into()));
        assert_eq!(at("FOO+5BAR", 1_720_000_000), (-14_400, true, "BAR".into()));
        assert_eq!(at("A3B,J60/0,300", 1_704_067_200), (-10_800, false, "A".into()));
        assert!(at("X0Y,0/0,J365/25", 0).1);
        for wrong in ["", "NOWHERE", "FOO+5BAR,", "FOO+5BAR,M13.1.1,J5", "FOO+200", "<A+3"] {
            assert!(Tz::named(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn an_abbreviation_that_changed_is_not_fixed() {
        let moscow = Tz::named("EUROPE/MOSCOW").unwrap();
        assert_eq!(moscow.known("MSK"), Some(None));
        assert_eq!(moscow.meaning("MSK", 1_400_000_000), Some((14_400, false)));
        assert_eq!(moscow.meaning("MSK", 1_500_000_000), Some((10_800, false)));
        let york = Tz::named("america/new_york").unwrap();
        assert_eq!(
            (york.name(), york.known("EST")),
            ("America/New_York", Some(Some((-18_000, false))))
        );
        assert_eq!(york.known("XYZ"), None);
    }
}
