//! Dates and times from their fields.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult};

use super::fields::{
    Field, FieldKind, Read, fraction, fraction_of_second, small_number, split, whole_number,
};
use super::tokens::date_token;
use super::zone::{abbreviation_offset, zone_offset};
use super::zone_names::{Zone, displacement, zone_abbreviation};
use super::{
    DAY, DateOrder, Fault, Settings, Special, Tm, Token, Tz, Unit, days_in_month, field,
    named_zone, now, settings,
};

/// What a text of a date is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A date and an hour.
    Date,
    /// 1970-01-01.
    Epoch,
    /// After all.
    Late,
    /// Before all.
    Early,
}

/// The parts of a text of a date.
#[derive(Debug)]
pub struct Decoded {
    /// What it is.
    pub kind: Kind,
    /// The date and the hour.
    pub tm: Tm,
    /// The seconds west of UTC of its zone, or of the one of the session.
    pub west: i32,
}

/// What a unit before a number says of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Prefix {
    Julian,
    Time,
    Other,
}

struct Decoder<'s> {
    s: &'s mut Session,
    set: Rc<Settings>,
    kind: Kind,
    tm: Tm,
    west: i32,
    /// The parts it has.
    have: u32,
    /// Whether the text is only of an hour, which can have a date for its zone.
    only_time: bool,
    has_text_month: bool,
    is_julian: bool,
    has_two_digits: bool,
    is_bc: bool,
    is_pm: Option<bool>,
    prefix: Option<Prefix>,
    named: Option<Rc<Tz>>,
    abbreviated: Option<(Rc<Tz>, String)>,
}

/// The date and the hour of a text whose fields fit in some bytes.
pub fn decode_date_time(s: &mut Session, text: &str, room: usize) -> Read<Decoded> {
    let fields = split(text, room)?;
    let mut d = Decoder::new(s, false)?;
    for (kind, text) in &fields {
        let mask = match kind {
            FieldKind::Date => d.date(text)?,
            FieldKind::Time => d.time(text)?,
            FieldKind::Zone => d.zone(text)?,
            FieldKind::Number => d.number(text)?,
            FieldKind::Word | FieldKind::Special => match d.word(text)? {
                Some(mask) => mask,
                None => continue,
            },
        };
        d.add(mask)?;
    }
    if d.prefix.is_some() {
        return Err(Fault::Format);
    }
    if d.kind == Kind::Date {
        d.finish_date()?;
    }
    Ok(Decoded { kind: d.kind, tm: d.tm, west: d.west })
}

/// The hour of a text whose fields fit in some bytes.
pub fn decode_time(s: &mut Session, text: &str, room: usize) -> Read<Decoded> {
    let fields = split(text, room)?;
    let mut d = Decoder::new(s, true)?;
    for (at, (kind, text)) in fields.iter().enumerate() {
        let mask = match kind {
            FieldKind::Date => d.date_of_time(text, &fields, at)?,
            FieldKind::Time => d.time(text)?,
            FieldKind::Zone => d.zone(text)?,
            FieldKind::Number => d.number_of_time(text, &fields, at)?,
            FieldKind::Word | FieldKind::Special => match d.word(text)? {
                Some(mask) => mask,
                None => continue,
            },
        };
        d.add(mask)?;
    }
    if d.prefix.is_some() {
        return Err(Fault::Format);
    }
    d.finish_time()?;
    Ok(Decoded { kind: d.kind, tm: d.tm, west: d.west })
}

fn is_last_date(fields: &[Field]) -> bool {
    fields.len() >= 2 && fields.last().is_some_and(|f| f.0 == FieldKind::Date)
}

/// Whether an hour is out of a day. `24:00:00` is not.
fn is_out_of_day(tm: &Tm) -> bool {
    !(0..=24).contains(&tm.hour)
        || !(0..60).contains(&tm.minute)
        || !(0..=60).contains(&tm.second)
        || !(0..=1_000_000).contains(&tm.micros)
        || tm.time() > DAY
}

impl Decoder<'_> {
    fn new(s: &mut Session, only_time: bool) -> SqlResult<Decoder<'_>> {
        let set = settings(s)?;
        Ok(Decoder {
            s,
            set,
            kind: Kind::Date,
            tm: Tm::default(),
            west: 0,
            have: 0,
            only_time,
            has_text_month: false,
            is_julian: false,
            has_two_digits: false,
            is_bc: false,
            is_pm: None,
            prefix: None,
            named: None,
            abbreviated: None,
        })
    }

    fn add(&mut self, mask: u32) -> Read<()> {
        if self.have & mask != 0 {
            return Err(Fault::Format);
        }
        self.have |= mask;
        Ok(())
    }

    fn has(&self, whole: u32) -> bool {
        self.have & whole == whole
    }

    /// The parts it has for a number, which in an hour is never of the date.
    fn known(&self) -> u32 {
        self.have | if self.only_time { field::DATE } else { 0 }
    }

    /// Numbers that end in the offset of a zone.
    fn number_with_zone(&mut self, text: &str) -> Read<u32> {
        if self.has(field::TIME) {
            return Err(Fault::Format);
        }
        let at = text.find('-').ok_or(Fault::Format)?;
        self.west = displacement(&text[at..])?;
        Ok(self.number_field(&text[..at], self.known())? | field::ZONE)
    }

    fn zone_with_name(&mut self, text: &str) -> Read<u32> {
        let zone = named_zone(self.s, text).ok_or_else(|| Fault::Zone(text.into()))?;
        self.named = Some(zone);
        Ok(field::ZONE)
    }

    fn date(&mut self, text: &str) -> Read<u32> {
        if self.prefix == Some(Prefix::Julian) {
            let (day, rest) = small_number(text, Fault::Field)?;
            if day < 0 {
                return Err(Fault::Field);
            }
            self.tm.set_date(day);
            self.is_julian = true;
            self.west = displacement(rest)?;
            self.prefix = None;
            return Ok(field::DATE | field::TIME | field::ZONE);
        }
        if self.prefix.is_none() && !self.has(field::MONTH | field::DAY) {
            return self.only_date(text);
        }
        if self.prefix.is_none() && !text.starts_with(|c: char| c.is_ascii_digit()) {
            return self.zone_with_name(text);
        }
        if self.prefix.take().is_some_and(|p| p != Prefix::Time) {
            return Err(Fault::Format);
        }
        self.number_with_zone(text)
    }

    fn date_of_time(&mut self, text: &str, fields: &[Field], at: usize) -> Read<u32> {
        let has_time = fields.get(1).is_some_and(|f| f.0 == FieldKind::Time);
        if at == 0 && (is_last_date(fields) || has_time) {
            return self.only_date(text);
        }
        if text.starts_with(|c: char| c.is_ascii_digit()) {
            return self.number_with_zone(text);
        }
        self.zone_with_name(text)
    }

    /// The parts of a date with marks between them.
    fn only_date(&mut self, text: &str) -> Read<u32> {
        let parts = date_parts(text)?;
        let (mut known, mut mask, mut has_text_month) = (self.have, 0, false);
        let mut add = |part: u32| {
            if known & part != 0 {
                return Err(Fault::Format);
            }
            (known, mask) = (known | part, mask | part);
            Ok(known)
        };
        for word in parts.iter().filter(|p| p.starts_with(|c: char| c.is_ascii_alphabetic())) {
            match date_token(word) {
                // It is not a number either, which fails after the numbers that are before it.
                Some(Token::Ignored) => {}
                Some(Token::Month(month)) => {
                    self.tm.month = month;
                    has_text_month = true;
                    add(field::MONTH)?;
                }
                _ => return Err(Fault::Format),
            }
        }
        let mut known = add(0)?;
        let micros = self.tm.micros;
        for number in parts.iter().filter(|p| !matches!(date_token(p), Some(Token::Month(_)))) {
            known = add(self.plain_number(number, has_text_month, known)?)?;
        }
        self.tm.micros = micros;
        if known & !(field::YEAR_DAY | field::ZONE) != field::DATE {
            return Err(Fault::Format);
        }
        Ok(mask)
    }

    fn time(&mut self, text: &str) -> Read<u32> {
        if self.prefix.take().is_some_and(|p| p != Prefix::Time) {
            return Err(Fault::Format);
        }
        let time = TimeOfDay::parse(text, false)?;
        self.tm.hour = i32::try_from(time.hours).map_err(|_| Fault::Field)?;
        (self.tm.minute, self.tm.second, self.tm.micros) =
            (time.minutes, time.seconds, time.micros);
        if !self.only_time && is_out_of_day(&self.tm) {
            return Err(Fault::Field);
        }
        Ok(field::TIME)
    }

    fn zone(&mut self, text: &str) -> Read<u32> {
        self.west = displacement(text)?;
        Ok(field::ZONE)
    }

    /// A number after a word that says what it is.
    fn number_after(&mut self, prefix: Prefix, text: &str) -> Read<u32> {
        let (value, rest) = small_number(text, Fault::Field)?;
        if !rest.is_empty() && !rest.starts_with('.') {
            return Err(Fault::Format);
        }
        let mask = match prefix {
            Prefix::Julian if value < 0 => return Err(Fault::Field),
            Prefix::Julian => {
                self.tm.set_date(value);
                self.is_julian = true;
                if rest.is_empty() {
                    field::DATE
                } else {
                    self.tm.set_time((fraction(rest)? * DAY as f64) as i64);
                    field::DATE | field::TIME
                }
            }
            Prefix::Time => match self.number_field(text, self.have | field::DATE)? {
                field::TIME => field::TIME,
                _ => return Err(Fault::Format),
            },
            Prefix::Other => return Err(Fault::Format),
        };
        self.prefix = None;
        Ok(mask)
    }

    fn number(&mut self, text: &str) -> Read<u32> {
        if let Some(prefix) = self.prefix {
            return self.number_after(prefix, text);
        }
        let point = text.find('.');
        if point.is_some() && self.have & field::DATE == 0 {
            return self.only_date(text);
        }
        // Six digits are a year when there is already some part of a date and of a time.
        let is_whole = self.have & field::DATE == 0 || self.have & field::TIME == 0;
        if point.is_some_and(|at| at > 2) || (text.len() >= 6 && is_whole) {
            return self.number_field(text, self.have);
        }
        self.plain_number(text, self.has_text_month, self.have)
    }

    fn number_of_time(&mut self, text: &str, fields: &[Field], at: usize) -> Read<u32> {
        if let Some(prefix) = self.prefix {
            return self.number_after(prefix, text);
        }
        match text.find('.') {
            Some(_) if at == 0 && is_last_date(fields) => self.only_date(text),
            Some(at) if at > 2 => self.number_field(text, self.known()),
            Some(_) => Err(Fault::Format),
            None if text.len() > 4 => self.number_field(text, self.known()),
            None => self.plain_number(text, false, self.known()),
        }
    }

    /// A number that is one part of a date, by the parts there are already.
    fn plain_number(&mut self, text: &str, has_text_month: bool, known: u32) -> Read<u32> {
        let (value, rest) = small_number(text, Fault::Field)?;
        let digits = text.len() - rest.len();
        if digits == 0 {
            return Err(Fault::Format);
        }
        if rest.starts_with('.') {
            if digits > 2 {
                return self.number_field(text, known | field::DATE);
            }
            self.tm.micros = fraction_of_second(rest)?;
        } else if !rest.is_empty() {
            return Err(Fault::Format);
        }
        let known = known & field::DATE;
        if text.len() == 3 && known == field::YEAR && (1..=366).contains(&value) {
            self.tm.year_day = value;
            return Ok(field::YEAR_DAY | field::MONTH | field::DAY);
        }
        let is_year = text.len() >= 3 || self.set.order == DateOrder::Ymd;
        let part = match known {
            0 if is_year => field::YEAR,
            0 if self.set.order == DateOrder::Dmy => field::DAY,
            0 | field::YEAR | field::DAY => field::MONTH,
            field::MONTH if has_text_month && is_year => field::YEAR,
            field::MONTH => field::DAY,
            _ if known == field::YEAR | field::MONTH => {
                if has_text_month && text.len() >= 3 && self.has_two_digits {
                    // What was taken as the year is the day.
                    (self.tm.day, self.tm.year) = (self.tm.year, value);
                    self.has_two_digits = false;
                    return Ok(field::DAY);
                }
                field::DAY
            }
            _ if known == field::MONTH | field::DAY => field::YEAR,
            field::DATE => return self.number_field(text, known),
            _ => return Err(Fault::Format),
        };
        match part {
            field::YEAR => (self.tm.year, self.has_two_digits) = (value, text.len() <= 2),
            field::MONTH => self.tm.month = value,
            _ => self.tm.day = value,
        }
        Ok(part)
    }

    /// Digits that are a whole date or a whole hour.
    fn number_field(&mut self, text: &str, known: u32) -> Read<u32> {
        if !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return Err(Fault::Format);
        }
        // A year that does not fit loses its high bits, as the C library does.
        let part = |from: usize, to: usize| text[from..to].parse::<i64>().map_or(-1, |v| v as i32);
        let mut length = text.len();
        if let Some(point) = text.find('.') {
            self.tm.micros = fraction_of_second(&text[point..])?;
            length = point;
        } else if known & field::DATE != field::DATE && length >= 6 {
            self.tm.day = part(length - 2, length);
            self.tm.month = part(length - 4, length - 2);
            self.tm.year = part(0, length - 4);
            self.has_two_digits |= length == 6;
            return Ok(field::DATE);
        }
        if known & field::TIME == field::TIME || !matches!(length, 4 | 6) {
            return Err(Fault::Format);
        }
        (self.tm.hour, self.tm.minute) = (part(0, 2), part(2, 4));
        self.tm.second = if length == 6 { part(4, 6) } else { 0 };
        Ok(field::TIME)
    }

    /// A word. There is nothing to add for the ones that mean nothing.
    fn word(&mut self, text: &str) -> Read<Option<u32>> {
        if let Some(zone) = zone_abbreviation(self.s, &self.set, text)? {
            return Ok(Some(self.abbreviation(zone, text)));
        }
        let Some(token) = date_token(text) else {
            let zone = named_zone(self.s, text).ok_or(Fault::Format)?;
            self.named = Some(zone);
            return Ok(Some(field::ZONE));
        };
        let is_of_date = matches!(token, Token::Month(_) | Token::Weekday(_));
        if self.only_time && is_of_date {
            return Err(Fault::Format);
        }
        let mut mask = token.mask();
        match token {
            Token::Ignored => return Ok(None),
            Token::Reserved(word) if self.only_time => mask = self.time_word(word)?,
            Token::Reserved(word) => mask = self.date_word(word)?,
            Token::Month(month) => {
                let is_day = self.have & field::MONTH != 0
                    && !self.has_text_month
                    && self.have & field::DAY == 0
                    && (1..=31).contains(&self.tm.month);
                if is_day {
                    // What was taken as the month is the day.
                    self.tm.day = self.tm.month;
                    mask = field::DAY;
                }
                (self.has_text_month, self.tm.month) = (true, month);
            }
            Token::Weekday(day) => self.tm.weekday = day,
            Token::Dst(seconds) => {
                self.tm.is_dst = Some(true);
                self.west -= seconds;
            }
            Token::Meridian(is_pm) => self.is_pm = Some(is_pm),
            Token::Era(is_bc) => self.is_bc = is_bc,
            Token::Unit(unit) => {
                self.set_prefix(if unit == Unit::Julian { Prefix::Julian } else { Prefix::Other })?;
            }
            Token::Time if !self.only_time && !self.has(field::DATE) => return Err(Fault::Format),
            Token::Time => self.set_prefix(Prefix::Time)?,
            Token::Ago => return Err(Fault::Format),
        }
        Ok(Some(mask))
    }

    fn set_prefix(&mut self, prefix: Prefix) -> Read<()> {
        match self.prefix.replace(prefix) {
            Some(_) => Err(Fault::Format),
            None => Ok(()),
        }
    }

    fn abbreviation(&mut self, zone: Zone, word: &str) -> u32 {
        match zone {
            Zone::Fixed(east, is_dst) => {
                (self.tm.is_dst, self.west) = (Some(is_dst), -east);
                field::ZONE | if is_dst { field::DST_ZONE } else { 0 }
            }
            Zone::Dynamic(zone) => {
                self.abbreviated = Some((zone, word.into()));
                field::ZONE | field::DYNAMIC_ZONE
            }
        }
    }

    fn midnight(&mut self) {
        (self.tm.hour, self.tm.minute, self.tm.second) = (0, 0, 0);
    }

    fn date_word(&mut self, word: Special) -> Read<u32> {
        let mut day = |days: i32| -> Read<u32> {
            let today = now(self.s)?.julian_day();
            self.tm.set_date(today + days);
            Ok(field::DATE)
        };
        let all = field::DATE | field::TIME | field::ZONE;
        self.kind = match word {
            Special::Yesterday => return day(-1),
            Special::Today => return day(0),
            Special::Tomorrow => return day(1),
            Special::Now => {
                self.tm = now(self.s)?;
                self.west = -self.tm.east;
                Kind::Date
            }
            Special::Zulu => {
                self.midnight();
                self.west = 0;
                return Ok(field::TIME | field::ZONE);
            }
            Special::Epoch => Kind::Epoch,
            Special::Late => Kind::Late,
            Special::Early => Kind::Early,
        };
        Ok(all)
    }

    fn time_word(&mut self, word: Special) -> Read<u32> {
        match word {
            Special::Now => {
                self.tm = now(self.s)?;
                Ok(field::TIME)
            }
            Special::Zulu => {
                self.midnight();
                self.tm.is_dst = Some(false);
                Ok(field::TIME | field::ZONE)
            }
            _ => Err(Fault::Format),
        }
    }

    /// Changes an hour of twelve to one of a day.
    fn apply_meridian(&mut self) -> Read<()> {
        let Some(is_pm) = self.is_pm else { return Ok(()) };
        if self.tm.hour > 12 {
            return Err(Fault::Field);
        }
        self.tm.hour = self.tm.hour % 12 + if is_pm { 12 } else { 0 };
        Ok(())
    }

    /// `dst` goes only after an abbreviation that is always the same.
    fn no_dst_word(&self) -> Read<()> {
        if self.have & field::DST_WORD != 0 { Err(Fault::Format) } else { Ok(()) }
    }

    fn finish_date(&mut self) -> Read<()> {
        let years = (self.is_julian, self.has_two_digits, self.is_bc);
        validate_date(self.have, years, &mut self.tm)?;
        self.apply_meridian()?;
        if !self.has(field::DATE) {
            return Err(Fault::Format);
        }
        if let Some(zone) = &self.named {
            self.no_dst_word()?;
            self.west = zone_offset(&mut self.tm, zone);
        }
        if let Some((zone, word)) = &self.abbreviated {
            self.no_dst_word()?;
            self.west = abbreviation_offset(&mut self.tm, word, zone);
        }
        if self.have & field::ZONE == 0 {
            self.no_dst_word()?;
            self.west = zone_offset(&mut self.tm, &self.set.zone);
        }
        Ok(())
    }

    /// The hour at the date of the text or, without one, today.
    fn at_some_day(&mut self) -> Read<Tm> {
        self.no_dst_word()?;
        if self.have & field::DATE == 0 {
            let today = now(self.s)?;
            let (year, month, day) = (today.year, today.month, today.day);
            return Ok(Tm { year, month, day, ..self.tm.clone() });
        }
        if self.has(field::DATE) { Ok(self.tm.clone()) } else { Err(Fault::Format) }
    }

    fn finish_time(&mut self) -> Read<()> {
        let years = (self.is_julian, self.has_two_digits, self.is_bc);
        validate_date(self.have, years, &mut self.tm)?;
        self.apply_meridian()?;
        if is_out_of_day(&self.tm) {
            return Err(Fault::Field);
        }
        if !self.has(field::TIME) {
            return Err(Fault::Format);
        }
        if let Some(zone) = self.named.clone() {
            self.no_dst_word()?;
            self.west = match zone.only_offset() {
                Some(east) => -east,
                None if !self.has(field::DATE) => return Err(Fault::Format),
                None => zone_offset(&mut self.tm, &zone),
            };
        }
        if let Some((zone, word)) = self.abbreviated.clone() {
            let mut at = self.at_some_day()?;
            self.west = abbreviation_offset(&mut at, &word, &zone);
            self.tm.is_dst = at.is_dst;
        }
        if self.have & field::ZONE == 0 {
            let mut at = self.at_some_day()?;
            self.west = zone_offset(&mut at, &self.set.zone);
            self.tm.is_dst = at.is_dst;
        }
        Ok(())
    }
}

/// The numbers and the words of a date. One character after each of them is a mark.
fn date_parts(text: &str) -> Read<Vec<&str>> {
    let mut parts = vec![];
    let mut rest = text;
    while !rest.is_empty() && parts.len() < super::MAX_FIELDS {
        rest = rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let is_digit = rest.starts_with(|c: char| c.is_ascii_digit());
        let same = |c: char| if is_digit { c.is_ascii_digit() } else { c.is_ascii_alphabetic() };
        let length = rest.find(|c| !same(c)).unwrap_or(rest.len());
        if length == 0 {
            return Err(Fault::Format);
        }
        parts.push(&rest[..length]);
        rest = rest.get(length + 1..).unwrap_or_default();
    }
    Ok(parts)
}

/// Checks the parts of a date that there are, and gives the year its century and its era. The years are Julian days, have
/// two digits or are before the first one.
pub fn validate_date(
    have: u32,
    (is_julian, has_two_digits, is_bc): (bool, bool, bool),
    tm: &mut Tm,
) -> Read<()> {
    if have & field::YEAR != 0 && !is_julian {
        if tm.year < 0 || (tm.year == 0 && (is_bc || !has_two_digits)) {
            return Err(Fault::Field);
        }
        if is_bc {
            tm.year = 1 - tm.year;
        } else if has_two_digits {
            tm.year += match tm.year {
                0..70 => 2000,
                70..100 => 1900,
                _ => 0,
            };
        }
    }
    if have & field::YEAR_DAY != 0 {
        let first = super::julian_day(tm.year, 1, 1);
        tm.set_date(first.wrapping_add(tm.year_day - 1));
    }
    let is_month_wrong = have & field::MONTH != 0 && !(1..=12).contains(&tm.month);
    if is_month_wrong || (have & field::DAY != 0 && !(1..=31).contains(&tm.day)) {
        return Err(Fault::MonthOrDay);
    }
    if have & field::DATE == field::DATE && tm.day > days_in_month(tm.year, tm.month) {
        return Err(Fault::Field);
    }
    Ok(())
}

/// An hour that can be longer than a day.
pub struct TimeOfDay {
    pub hours: i64,
    pub minutes: i32,
    pub seconds: i32,
    pub micros: i32,
}

impl TimeOfDay {
    /// `hh:mm`, `hh:mm:ss` or `mm:ss.f`. Two numbers can also be minutes and seconds.
    pub fn parse(text: &str, is_minutes: bool) -> Read<TimeOfDay> {
        let (hours, rest) = whole_number(text);
        let mut hours = hours.ok_or(Fault::Field)?;
        let rest = rest.strip_prefix(':').ok_or(Fault::Format)?;
        let (mut minutes, rest) = small_number(rest, Fault::Field)?;
        let (mut seconds, mut micros) = (0, 0);
        if rest.starts_with('.') || (rest.is_empty() && is_minutes) {
            if !rest.is_empty() {
                micros = fraction_of_second(rest)?;
            }
            seconds = minutes;
            minutes = i32::try_from(hours).map_err(|_| Fault::Field)?;
            hours = 0;
        } else if let Some(rest) = rest.strip_prefix(':') {
            let (value, rest) = small_number(rest, Fault::Field)?;
            seconds = value;
            if rest.starts_with('.') {
                micros = fraction_of_second(rest)?;
            } else if !rest.is_empty() {
                return Err(Fault::Format);
            }
        } else if !rest.is_empty() {
            return Err(Fault::Format);
        }
        let is_good = hours >= 0 && (0..60).contains(&minutes) && (0..=60).contains(&seconds);
        if !is_good {
            return Err(Fault::Field);
        }
        Ok(TimeOfDay { hours, minutes, seconds, micros })
    }
}
