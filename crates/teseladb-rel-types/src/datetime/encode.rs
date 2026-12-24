//! The text of dates, times and intervals.

use std::fmt::Write;

use super::{
    DateOrder, DateStyle, HOUR, Interval, IntervalStyle, MINUTE, SECOND, Settings, Tm, weekday,
};

/// The names of the months, as they are written in full.
pub(crate) const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
/// The names of the days.
pub(crate) const DAYS: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
/// How much of an abbreviation of a zone is written.
const MAX_ZONE: usize = 10;

/// Writes to a text, which never fails.
macro_rules! put {
    ($out:expr, $($format:tt)*) => { _ = write!($out, $($format)*) };
}

/// Seconds with the decimals that are not zero, without their sign.
fn put_seconds(out: &mut String, seconds: i32, micros: i32, width: usize) {
    put!(out, "{:01$}", seconds.unsigned_abs(), width);
    if micros != 0 {
        let decimals = format!("{:06}", micros.unsigned_abs());
        put!(out, ".{}", decimals.trim_end_matches('0'));
    }
}

/// The distance of a zone to UTC.
fn put_zone(out: &mut String, west: i32, style: DateStyle) {
    let seconds = west.unsigned_abs();
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    put!(out, "{}{hours:02}", if west <= 0 { '+' } else { '-' });
    if rest != 0 {
        put!(out, ":{minutes:02}:{rest:02}");
    } else if minutes != 0 || style == DateStyle::Xsd {
        put!(out, ":{minutes:02}");
    }
}

/// The date, without its era.
fn put_date(out: &mut String, tm: &Tm, style: DateStyle, order: DateOrder) {
    let year = if tm.year > 0 { tm.year } else { 1 - tm.year };
    let (month, day) = (tm.month, tm.day);
    let mark = match style {
        DateStyle::Iso | DateStyle::Xsd => {
            put!(out, "{year:04}-{month:02}-{day:02}");
            return;
        }
        DateStyle::German => {
            put!(out, "{day:02}.{month:02}.{year:04}");
            return;
        }
        DateStyle::Sql => '/',
        DateStyle::Traditional => '-',
    };
    let (one, two) = if order == DateOrder::Dmy { (day, month) } else { (month, day) };
    put!(out, "{one:02}{mark}{two:02}{mark}{year:04}");
}

fn put_era(out: &mut String, tm: &Tm) {
    if tm.year <= 0 {
        out.push_str(" BC");
    }
}

fn put_time(out: &mut String, tm: &Tm) {
    put!(out, "{:02}:{:02}:", tm.hour, tm.minute);
    put_seconds(out, tm.second, tm.micros, 2);
}

/// A date.
pub fn encode_date(tm: &Tm, settings: &Settings, style: DateStyle) -> String {
    let mut out = String::new();
    put_date(&mut out, tm, style, settings.order);
    put_era(&mut out, tm);
    out
}

/// An hour, with the seconds west of UTC of its zone if it has one.
pub fn encode_time(tm: &Tm, west: Option<i32>, style: DateStyle) -> String {
    let mut out = String::new();
    put_time(&mut out, tm);
    if let Some(west) = west {
        put_zone(&mut out, west, style);
    }
    out
}

/// A date and an hour, with their zone if they have one.
pub fn encode_date_time(tm: &Tm, settings: &Settings, style: DateStyle) -> String {
    let mut out = String::new();
    let is_iso = matches!(style, DateStyle::Iso | DateStyle::Xsd);
    if style == DateStyle::Traditional {
        let day = weekday(tm.julian_day()) as usize;
        let month = &MONTHS[(tm.month - 1) as usize][..3];
        put!(out, "{} ", &DAYS[day][..3]);
        if settings.order == DateOrder::Dmy {
            put!(out, "{:02} {month} ", tm.day);
        } else {
            put!(out, "{month} {:02} ", tm.day);
        }
        put_time(&mut out, tm);
        put!(out, " {:04}", if tm.year > 0 { tm.year } else { 1 - tm.year });
    } else {
        put_date(&mut out, tm, style, settings.order);
        out.push(if style == DateStyle::Xsd { 'T' } else { ' ' });
        put_time(&mut out, tm);
    }
    if tm.is_dst.is_some() {
        match &tm.zone {
            Some(name) if !is_iso => {
                let length = name.len().min(MAX_ZONE);
                put!(out, " {}", name.get(..length).unwrap_or(name));
            }
            _ => put_zone(&mut out, -tm.east, style),
        }
    }
    put_era(&mut out, tm);
    out
}

/// An interval in the parts that are written.
pub(crate) struct Parts {
    pub years: i32,
    pub months: i32,
    pub days: i64,
    pub hours: i64,
    pub minutes: i32,
    pub seconds: i32,
    pub micros: i32,
}

impl Parts {
    pub fn of(interval: Interval) -> Parts {
        let time = interval.time;
        Parts {
            years: interval.months / 12,
            months: interval.months % 12,
            days: interval.days.into(),
            hours: time / HOUR,
            minutes: (time % HOUR / MINUTE) as i32,
            seconds: (time % MINUTE / SECOND) as i32,
            micros: (time % SECOND) as i32,
        }
    }

    fn signs(&self) -> [i64; 7] {
        let small = [self.minutes, self.seconds, self.micros].map(i64::from);
        let [minutes, seconds, micros] = small;
        let (years, months) = (self.years.into(), self.months.into());
        [years, months, self.days, self.hours, minutes, seconds, micros].map(i64::signum)
    }

    fn put_time(&self, out: &mut String) {
        put!(out, "{}:{:02}:", self.hours.unsigned_abs(), self.minutes.unsigned_abs());
        put_seconds(out, self.seconds, self.micros, 2);
    }

    /// `+1-2 -3 +4:05:06`.
    fn standard(&self, out: &mut String) {
        let signs = self.signs();
        let [year, month, day, time @ ..] = signs;
        let (has_months, has_day) = (year != 0 || month != 0, day != 0);
        let has_time = has_day || time.iter().any(|s| *s != 0);
        let (is_negative, is_positive) = (signs.contains(&-1), signs.contains(&1));
        let (years, months) = (self.years.unsigned_abs(), self.months.unsigned_abs());
        let days = self.days.unsigned_abs();
        if !is_negative && !is_positive {
            out.push('0');
            return;
        }
        if is_negative && is_positive || has_months && has_time {
            let sign = |is_negative: bool| if is_negative { '-' } else { '+' };
            put!(out, "{}{years}-{months} ", sign(year < 0 || month < 0));
            put!(out, "{}{days} {}", sign(day < 0), sign(time.contains(&-1)));
            self.put_time(out);
            return;
        }
        if is_negative {
            out.push('-');
        }
        if has_months {
            put!(out, "{years}-{months}");
            return;
        }
        if has_day {
            put!(out, "{days} ");
        }
        self.put_time(out);
    }

    /// `P1Y2M-3DT4H5M6S`.
    fn iso(&self, out: &mut String) {
        if self.signs() == [0; 7] {
            out.push_str("PT0S");
            return;
        }
        let put_part = |out: &mut String, value: i64, unit: char| {
            if value != 0 {
                put!(out, "{value}{unit}");
            }
        };
        out.push('P');
        put_part(out, self.years.into(), 'Y');
        put_part(out, self.months.into(), 'M');
        put_part(out, self.days, 'D');
        let has_seconds = self.seconds != 0 || self.micros != 0;
        if self.hours != 0 || self.minutes != 0 || has_seconds {
            out.push('T');
        }
        put_part(out, self.hours, 'H');
        put_part(out, self.minutes.into(), 'M');
        if has_seconds {
            if self.seconds < 0 || self.micros < 0 {
                out.push('-');
            }
            put_seconds(out, self.seconds, self.micros, 0);
            out.push('S');
        }
    }

    /// `1 year 2 mons -3 days +04:05:06`.
    fn short(&self, out: &mut String) {
        let mut is_before = false;
        let dates = [(self.years.into(), "year"), (self.months.into(), "mon"), (self.days, "day")];
        for (value, unit) in dates.into_iter().filter(|(value, _)| *value != 0) {
            let space = if out.is_empty() { "" } else { " " };
            let plus = if is_before && value > 0 { "+" } else { "" };
            put!(out, "{space}{plus}{value} {unit}{}", if value == 1 { "" } else { "s" });
            is_before = value < 0;
        }
        let [.., hours, minutes, seconds, micros] = self.signs();
        let time = [hours, minutes, seconds, micros];
        if out.is_empty() || time != [0; 4] {
            let space = if out.is_empty() { "" } else { " " };
            let sign = match time.contains(&-1) {
                true => "-",
                false if is_before => "+",
                false => "",
            };
            let (hours, minutes) = (self.hours.unsigned_abs(), self.minutes.unsigned_abs());
            put!(out, "{space}{sign}{hours:02}:{minutes:02}:");
            put_seconds(out, self.seconds, self.micros, 2);
        }
    }

    /// `@ 1 year 2 mons -3 days 4 hours 5 mins 6 secs ago`.
    fn verbose(&self, out: &mut String) {
        out.push('@');
        // The sign of the first part, which the others are written against.
        let mut first: Option<bool> = None;
        for (value, unit) in [
            (self.years.into(), "year"),
            (self.months.into(), "mon"),
            (self.days, "day"),
            (self.hours, "hour"),
            (self.minutes.into(), "min"),
        ] {
            if value == 0 {
                continue;
            }
            let value = if *first.get_or_insert(value < 0) { -value } else { value };
            put!(out, " {value} {unit}{}", if value == 1 { "" } else { "s" });
        }
        if self.seconds != 0 || self.micros != 0 {
            let is_negative = self.seconds < 0 || (self.seconds == 0 && self.micros < 0);
            let is_against = *first.get_or_insert(is_negative) != is_negative;
            out.push_str(if is_against { " -" } else { " " });
            put_seconds(out, self.seconds, self.micros, 0);
            let is_one = self.seconds.abs() == 1 && self.micros == 0;
            put!(out, " sec{}", if is_one { "" } else { "s" });
        }
        match first {
            None => out.push_str(" 0"),
            Some(true) => out.push_str(" ago"),
            Some(false) => {}
        }
    }
}

/// An interval.
pub fn encode_interval(interval: Interval, style: IntervalStyle) -> String {
    let (parts, mut out) = (Parts::of(interval), String::new());
    match style {
        IntervalStyle::Standard => parts.standard(&mut out),
        IntervalStyle::Iso => parts.iso(&mut out),
        IntervalStyle::Short => parts.short(&mut out),
        IntervalStyle::Verbose => parts.verbose(&mut out),
    }
    out
}
