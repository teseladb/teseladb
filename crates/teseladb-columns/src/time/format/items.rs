//! A pattern cut into its items.

use super::{Fixed, Item, Numeric, Pad, ParseError};

const fn zeros(part: Numeric) -> Item<'static> {
    Item::Numeric(part, Pad::Zero)
}

const fn spaces(part: Numeric) -> Item<'static> {
    Item::Numeric(part, Pad::Space)
}

const fn plain(part: Numeric) -> Item<'static> {
    Item::Numeric(part, Pad::None)
}

/// `%D` and `%x`: the month, the day and the two digits of the year.
static MONTH_DAY_YEAR: [Item<'static>; 5] = [
    zeros(Numeric::Month),
    Item::Literal("/"),
    zeros(Numeric::Day),
    Item::Literal("/"),
    zeros(Numeric::YearMod100),
];
/// `%F`: the year, the month and the day.
static YEAR_MONTH_DAY: [Item<'static>; 5] = [
    zeros(Numeric::Year),
    Item::Literal("-"),
    zeros(Numeric::Month),
    Item::Literal("-"),
    zeros(Numeric::Day),
];
/// `%v`: the day, the short name of the month and the year.
static DAY_MONTH_YEAR: [Item<'static>; 5] = [
    spaces(Numeric::Day),
    Item::Literal("-"),
    Item::Fixed(Fixed::ShortMonthName),
    Item::Literal("-"),
    zeros(Numeric::Year),
];
/// `%R`: the hour and the minute.
static HOUR_MINUTE: [Item<'static>; 3] =
    [zeros(Numeric::Hour), Item::Literal(":"), zeros(Numeric::Minute)];
/// `%T` and `%X`: the hour, the minute and the second.
static HOUR_MINUTE_SECOND: [Item<'static>; 5] = [
    zeros(Numeric::Hour),
    Item::Literal(":"),
    zeros(Numeric::Minute),
    Item::Literal(":"),
    zeros(Numeric::Second),
];
/// `%r`: the time of a clock of twelve hours.
static TWELVE_HOURS: [Item<'static>; 7] = [
    zeros(Numeric::Hour12),
    Item::Literal(":"),
    zeros(Numeric::Minute),
    Item::Literal(":"),
    zeros(Numeric::Second),
    Item::Space(" "),
    Item::Fixed(Fixed::UpperAmPm),
];
/// `%c`: the day of the week, the month, the day, the time and the year.
static DATE_AND_TIME: [Item<'static>; 13] = [
    Item::Fixed(Fixed::ShortWeekdayName),
    Item::Space(" "),
    Item::Fixed(Fixed::ShortMonthName),
    Item::Space(" "),
    spaces(Numeric::Day),
    Item::Space(" "),
    zeros(Numeric::Hour),
    Item::Literal(":"),
    zeros(Numeric::Minute),
    Item::Literal(":"),
    zeros(Numeric::Second),
    Item::Space(" "),
    zeros(Numeric::Year),
];

/// The items of a pattern, one at a time. A specifier there is not gives [`Item::Error`] and the items go on
/// after it.
#[derive(Debug, Clone)]
pub struct StrftimeItems<'a> {
    rest: &'a str,
    /// What is left of a specifier that stands for several items.
    queue: &'static [Item<'static>],
}

impl<'a> StrftimeItems<'a> {
    /// The items of a pattern.
    #[must_use]
    pub const fn new(pattern: &'a str) -> Self {
        Self { rest: pattern, queue: &[] }
    }

    /// All the items of the pattern.
    ///
    /// # Errors
    ///
    /// [`ParseError::BadFormat`] when the pattern has a specifier there is not.
    pub fn parse(self) -> Result<Vec<Item<'a>>, ParseError> {
        self.map(|item| if item == Item::Error { Err(ParseError::BadFormat) } else { Ok(item) })
            .collect()
    }

    /// The first item of a specifier that stands for several, with the rest of them queued.
    fn several(&mut self, items: &'static [Item<'static>]) -> Item<'a> {
        self.queue = &items[1..];
        items[0]
    }

    /// The item of the specifier `self.rest` starts with, after its `%`. What it read is taken from `self.rest`.
    fn specifier(&mut self) -> Item<'a> {
        let Some(first) = self.take() else { return Item::Error };
        let pad = match first {
            '-' => Some(Pad::None),
            '0' => Some(Pad::Zero),
            '_' => Some(Pad::Space),
            _ => None,
        };
        let alternate = first == '#';
        let letter = if pad.is_some() || alternate {
            let Some(letter) = self.take() else { return Item::Error };
            letter
        } else {
            first
        };
        if alternate && letter != 'z' {
            return Item::Error;
        }
        let item = match letter {
            'A' => Item::Fixed(Fixed::LongWeekdayName),
            'B' => Item::Fixed(Fixed::LongMonthName),
            'C' => zeros(Numeric::YearDiv100),
            'D' | 'x' => self.several(&MONTH_DAY_YEAR),
            'F' => self.several(&YEAR_MONTH_DAY),
            'G' => zeros(Numeric::IsoYear),
            'H' => zeros(Numeric::Hour),
            'I' => zeros(Numeric::Hour12),
            'M' => zeros(Numeric::Minute),
            'P' => Item::Fixed(Fixed::LowerAmPm),
            'R' => self.several(&HOUR_MINUTE),
            'S' => zeros(Numeric::Second),
            'T' | 'X' => self.several(&HOUR_MINUTE_SECOND),
            'U' => zeros(Numeric::WeekFromSun),
            'V' => zeros(Numeric::IsoWeek),
            'W' => zeros(Numeric::WeekFromMon),
            'Y' => zeros(Numeric::Year),
            'Z' => Item::Fixed(Fixed::TimezoneName),
            'a' => Item::Fixed(Fixed::ShortWeekdayName),
            'b' | 'h' => Item::Fixed(Fixed::ShortMonthName),
            'c' => self.several(&DATE_AND_TIME),
            'd' => zeros(Numeric::Day),
            'e' => spaces(Numeric::Day),
            'f' => zeros(Numeric::Nanosecond),
            'g' => zeros(Numeric::IsoYearMod100),
            'j' => zeros(Numeric::Ordinal),
            'k' => spaces(Numeric::Hour),
            'l' => spaces(Numeric::Hour12),
            'm' => zeros(Numeric::Month),
            'n' => Item::Space("\n"),
            'p' => Item::Fixed(Fixed::UpperAmPm),
            'q' => plain(Numeric::Quarter),
            'r' => self.several(&TWELVE_HOURS),
            's' => plain(Numeric::Timestamp),
            't' => Item::Space("\t"),
            'u' => plain(Numeric::WeekdayFromMon),
            'v' => self.several(&DAY_MONTH_YEAR),
            'w' => plain(Numeric::NumDaysFromSun),
            'y' => zeros(Numeric::YearMod100),
            'z' if alternate => Item::Fixed(Fixed::TimezoneOffsetPermissive),
            'z' => Item::Fixed(Fixed::TimezoneOffset),
            '+' => Item::Fixed(Fixed::RFC3339),
            ':' => self.colons(),
            '.' => match self.take() {
                Some('f') => Item::Fixed(Fixed::Nanosecond),
                Some('3') => self.fraction(Fixed::Nanosecond3),
                Some('6') => self.fraction(Fixed::Nanosecond6),
                Some('9') => self.fraction(Fixed::Nanosecond9),
                _ => Item::Error,
            },
            '3' => self.fraction(Fixed::Nanosecond3NoDot),
            '6' => self.fraction(Fixed::Nanosecond6NoDot),
            '9' => self.fraction(Fixed::Nanosecond9NoDot),
            '%' => Item::Literal("%"),
            _ => Item::Error,
        };
        // The padding can be changed only of a number that is the whole of its specifier.
        match (pad, item) {
            (None, item) => item,
            (Some(pad), Item::Numeric(part, _)) if self.queue.is_empty() => {
                Item::Numeric(part, pad)
            }
            (Some(_), _) => Item::Error,
        }
    }

    /// The next character of the pattern, taken from it.
    fn take(&mut self) -> Option<char> {
        let mut letters = self.rest.chars();
        let letter = letters.next()?;
        self.rest = letters.as_str();
        Some(letter)
    }

    /// A fraction of a fixed count of digits, which ends in `f`.
    fn fraction(&mut self, part: Fixed) -> Item<'a> {
        if self.take() == Some('f') { Item::Fixed(part) } else { Item::Error }
    }

    /// An offset written with colons: `%:z`, `%::z` or `%:::z`. The first colon is already read.
    fn colons(&mut self) -> Item<'a> {
        let offsets = [
            ("::z", Fixed::TimezoneOffsetTripleColon),
            (":z", Fixed::TimezoneOffsetDoubleColon),
            ("z", Fixed::TimezoneOffsetColon),
        ];
        for (end, part) in offsets {
            if let Some(rest) = self.rest.strip_prefix(end) {
                self.rest = rest;
                return Item::Fixed(part);
            }
        }
        Item::Error
    }
}

impl<'a> Iterator for StrftimeItems<'a> {
    type Item = Item<'a>;

    fn next(&mut self) -> Option<Item<'a>> {
        if let Some((item, queue)) = self.queue.split_first() {
            self.queue = queue;
            return Some(*item);
        }
        let first = self.rest.chars().next()?;
        if first == '%' {
            self.rest = &self.rest[1..];
            return Some(self.specifier());
        }
        // A run of white space is one item, and so is a run of anything else up to a `%` or to white space.
        let space = first.is_whitespace();
        let end = self
            .rest
            .find(|letter: char| {
                if space {
                    !letter.is_whitespace()
                } else {
                    letter.is_whitespace() || letter == '%'
                }
            })
            .unwrap_or(self.rest.len());
        let (run, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(if space { Item::Space(run) } else { Item::Literal(run) })
    }
}
