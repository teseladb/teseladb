//! The formats of dates: the fields, their names and the text between them.

use teseladb_rel_core::{SqlError, SqlResult, states};

use crate::numutils::is_space;

/// What a field is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// `AD` or `BC`, with dots or without them.
    Era(bool),
    /// `AM` or `PM`, with dots or without them.
    Meridian(bool),
    Century,
    DayName,
    DayShort,
    YearDay,
    Day,
    Weekday,
    /// Some decimals of a second.
    Fraction(u32),
    Exact,
    Hour24,
    Hour12,
    IsoYearDay,
    IsoWeekday,
    IsoWeek,
    /// Some of the last digits of the year.
    IsoYear(usize),
    Julian,
    Minute,
    Month,
    MonthName,
    MonthShort,
    Milliseconds,
    Offset,
    Quarter,
    Roman,
    SecondOfDay,
    Second,
    ZoneHour,
    ZoneMinute,
    Zone,
    Microseconds,
    Week,
    MonthWeek,
    YearWithComma,
    /// Some of the last digits of the year.
    Year(usize),
}

/// The calendar that a field is of. A format cannot have fields of two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Calendar {
    #[default]
    None,
    Gregorian,
    IsoWeek,
}

/// The letters of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    Upper,
    Lower,
    Title,
}

struct Key {
    /// In upper case, in lower case and with a capital letter.
    names: [&'static str; 3],
    field: Field,
    is_digit: bool,
    calendar: Calendar,
}

const fn key(names: [&'static str; 3], field: Field, is_digit: bool, calendar: Calendar) -> Key {
    Key { names, field, is_digit, calendar }
}

/// The fields. One whose name starts with the name of another goes before it.
const KEYS: &[Key] = &[
    key(["A.D.", "a.d.", ""], Field::Era(true), false, Calendar::None),
    key(["A.M.", "a.m.", ""], Field::Meridian(true), false, Calendar::None),
    key(["AD", "ad", ""], Field::Era(false), false, Calendar::None),
    key(["AM", "am", ""], Field::Meridian(false), false, Calendar::None),
    key(["B.C.", "b.c.", ""], Field::Era(true), false, Calendar::None),
    key(["BC", "bc", ""], Field::Era(false), false, Calendar::None),
    key(["CC", "cc", ""], Field::Century, true, Calendar::None),
    key(["DAY", "day", "Day"], Field::DayName, false, Calendar::None),
    key(["DDD", "ddd", ""], Field::YearDay, true, Calendar::Gregorian),
    key(["DD", "dd", ""], Field::Day, true, Calendar::Gregorian),
    key(["DY", "dy", "Dy"], Field::DayShort, false, Calendar::None),
    key(["D", "d", ""], Field::Weekday, true, Calendar::Gregorian),
    key(["FF1", "ff1", ""], Field::Fraction(1), true, Calendar::None),
    key(["FF2", "ff2", ""], Field::Fraction(2), true, Calendar::None),
    key(["FF3", "ff3", ""], Field::Fraction(3), true, Calendar::None),
    key(["FF4", "ff4", ""], Field::Fraction(4), true, Calendar::None),
    key(["FF5", "ff5", ""], Field::Fraction(5), true, Calendar::None),
    key(["FF6", "ff6", ""], Field::Fraction(6), true, Calendar::None),
    key(["FX", "fx", ""], Field::Exact, false, Calendar::None),
    key(["HH24", "hh24", ""], Field::Hour24, true, Calendar::None),
    key(["HH12", "hh12", ""], Field::Hour12, true, Calendar::None),
    key(["HH", "hh", ""], Field::Hour12, true, Calendar::None),
    key(["IDDD", "iddd", ""], Field::IsoYearDay, true, Calendar::IsoWeek),
    key(["ID", "id", ""], Field::IsoWeekday, true, Calendar::IsoWeek),
    key(["IW", "iw", ""], Field::IsoWeek, true, Calendar::IsoWeek),
    key(["IYYY", "iyyy", ""], Field::IsoYear(4), true, Calendar::IsoWeek),
    key(["IYY", "iyy", ""], Field::IsoYear(3), true, Calendar::IsoWeek),
    key(["IY", "iy", ""], Field::IsoYear(2), true, Calendar::IsoWeek),
    key(["I", "i", ""], Field::IsoYear(1), true, Calendar::IsoWeek),
    key(["J", "j", ""], Field::Julian, true, Calendar::None),
    key(["MI", "mi", ""], Field::Minute, true, Calendar::None),
    key(["MM", "mm", ""], Field::Month, true, Calendar::Gregorian),
    key(["MONTH", "month", "Month"], Field::MonthName, false, Calendar::Gregorian),
    key(["MON", "mon", "Mon"], Field::MonthShort, false, Calendar::Gregorian),
    key(["MS", "ms", ""], Field::Milliseconds, true, Calendar::None),
    key(["OF", "of", ""], Field::Offset, false, Calendar::None),
    key(["P.M.", "p.m.", ""], Field::Meridian(true), false, Calendar::None),
    key(["PM", "pm", ""], Field::Meridian(false), false, Calendar::None),
    key(["Q", "q", ""], Field::Quarter, true, Calendar::None),
    key(["RM", "rm", ""], Field::Roman, false, Calendar::Gregorian),
    key(["SSSSS", "sssss", ""], Field::SecondOfDay, true, Calendar::None),
    key(["SSSS", "ssss", ""], Field::SecondOfDay, true, Calendar::None),
    key(["SS", "ss", ""], Field::Second, true, Calendar::None),
    key(["TZH", "tzh", ""], Field::ZoneHour, false, Calendar::None),
    key(["TZM", "tzm", ""], Field::ZoneMinute, true, Calendar::None),
    key(["TZ", "tz", ""], Field::Zone, false, Calendar::None),
    key(["US", "us", ""], Field::Microseconds, true, Calendar::None),
    key(["WW", "ww", ""], Field::Week, true, Calendar::Gregorian),
    key(["W", "w", ""], Field::MonthWeek, true, Calendar::Gregorian),
    key(["Y,YYY", "y,yyy", ""], Field::YearWithComma, true, Calendar::Gregorian),
    key(["YYYY", "yyyy", ""], Field::Year(4), true, Calendar::Gregorian),
    key(["YYY", "yyy", ""], Field::Year(3), true, Calendar::Gregorian),
    key(["YY", "yy", ""], Field::Year(2), true, Calendar::Gregorian),
    key(["Y", "y", ""], Field::Year(1), true, Calendar::Gregorian),
];

/// A field of a format.
#[derive(Clone, Copy, Debug)]
pub struct Action {
    /// Its name, as the format has it.
    pub name: &'static str,
    pub field: Field,
    pub case: Case,
    pub is_digit: bool,
    pub calendar: Calendar,
    /// `FM`: without spaces nor zeros to fill its width.
    pub is_short: bool,
    /// `TM`: in the language of the session.
    pub is_local: bool,
    /// `TH` or `th`: the ending of an ordinal number.
    pub ordinal: Option<Case>,
}

/// A part of a format.
#[derive(Clone, Copy, Debug)]
pub enum Node {
    Action(Action),
    Text(char),
    Separator(char),
    Space(char),
}

impl Node {
    /// The character of a part that is not a field.
    pub fn character(&self) -> Option<char> {
        match self {
            Node::Action(_) => None,
            Node::Text(c) | Node::Separator(c) | Node::Space(c) => Some(*c),
        }
    }
}

/// Whether a byte is a mark of ASCII.
pub fn is_separator(byte: u8) -> bool {
    byte.is_ascii_punctuation()
}

fn find_key(text: &str) -> Option<(&'static Key, usize)> {
    KEYS.iter().find_map(|key| {
        let at = key.names.iter().position(|n| !n.is_empty() && text.starts_with(n))?;
        Some((key, at))
    })
}

/// The characters between double quotes, and what follows them.
pub fn quoted(text: &str, mut give: impl FnMut(char)) -> &str {
    let mut chars = text.chars();
    while let Some(mut c) = chars.next() {
        if c == '"' {
            break;
        }
        if c == '\\' {
            c = chars.next().unwrap_or(c);
        }
        give(c);
    }
    chars.as_str()
}

/// The character at the start of a text outside quotes, where a backslash can go before a quote, and what follows it.
pub fn plain(text: &str) -> Option<(char, &str)> {
    let text = if text.starts_with("\\\"") { &text[1..] } else { text };
    let c = text.chars().next()?;
    Some((c, &text[c.len_utf8()..]))
}

/// The parts of a format. A standard one only has some separators.
pub fn parse(format: &str, is_standard: bool) -> SqlResult<Vec<Node>> {
    let (mut nodes, mut rest) = (vec![], format);
    while !rest.is_empty() {
        let (mut is_short, mut is_local) = (false, false);
        if let Some(more) = rest.strip_prefix("FM").or_else(|| rest.strip_prefix("fm")) {
            (is_short, rest) = (true, more);
        } else if let Some(more) = rest.strip_prefix("TM").or_else(|| rest.strip_prefix("tm")) {
            (is_local, rest) = (true, more);
        }
        if let Some((key, at)) = find_key(rest) {
            let name = key.names[at];
            rest = &rest[name.len()..];
            let mut ordinal = None;
            for (suffix, case) in
                [("TH", Some(Case::Upper)), ("th", Some(Case::Lower)), ("SP", None)]
            {
                if let Some(more) = rest.strip_prefix(suffix) {
                    (ordinal, rest) = (case, more);
                    break;
                }
            }
            nodes.push(Node::Action(Action {
                name,
                field: key.field,
                case: [Case::Upper, Case::Lower, Case::Title][at],
                is_digit: key.is_digit,
                calendar: key.calendar,
                is_short,
                is_local,
                ordinal,
            }));
        } else if let Some(more) = rest.strip_prefix('"') {
            rest = quoted(more, |c| nodes.push(Node::Text(c)));
        } else if is_standard {
            let Some(c) = rest.chars().next() else { break };
            nodes.push(match c {
                ' ' => Node::Space(c),
                '-' | '.' | '/' | ',' | '\'' | ':' | ';' => Node::Separator(c),
                _ => {
                    let message = format!("invalid datetime format separator: \"{c}\"");
                    return Err(SqlError::new(states::INVALID_DATETIME_FORMAT, message));
                }
            });
            rest = &rest[1..];
        } else if let Some((c, more)) = plain(rest) {
            rest = more;
            nodes.push(match u8::try_from(c) {
                Ok(b) if is_separator(b) => Node::Separator(c),
                Ok(b) if is_space(b) => Node::Space(c),
                _ => Node::Text(c),
            });
        }
    }
    Ok(nodes)
}

/// What the fields of a format say of its type.
#[derive(Clone, Copy, Debug, Default)]
pub struct Contents {
    pub has_date: bool,
    pub has_time: bool,
    pub has_zone: bool,
}

impl Contents {
    /// What a format has.
    pub fn of(nodes: &[Node]) -> Contents {
        let mut contents = Contents::default();
        for node in nodes {
            let Node::Action(action) = node else { continue };
            match action.field {
                // The week of ISO 8601 is not looked at, as in the reference.
                Field::Exact | Field::IsoWeek => {}
                Field::Meridian(_)
                | Field::Hour12
                | Field::Hour24
                | Field::Minute
                | Field::Second
                | Field::Milliseconds
                | Field::Microseconds
                | Field::Fraction(_)
                | Field::SecondOfDay => contents.has_time = true,
                Field::Zone | Field::Offset | Field::ZoneHour | Field::ZoneMinute => {
                    contents.has_zone = true;
                }
                _ => contents.has_date = true,
            }
        }
        contents
    }
}

/// The ending of an ordinal number.
pub fn ordinal(number: &str, case: Case) -> SqlResult<&'static str> {
    let bytes = number.as_bytes();
    let last = bytes.last().filter(|b| b.is_ascii_digit()).ok_or_else(|| {
        let message = format!("\"{number}\" is not a number");
        SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
    })?;
    let is_teen = bytes.len() > 1 && bytes[bytes.len() - 2] == b'1';
    let (upper, lower) = match last {
        b'1' if !is_teen => ("ST", "st"),
        b'2' if !is_teen => ("ND", "nd"),
        b'3' if !is_teen => ("RD", "rd"),
        _ => ("TH", "th"),
    };
    Ok(if case == Case::Upper { upper } else { lower })
}
