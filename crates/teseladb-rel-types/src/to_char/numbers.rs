//! The formats of numbers, and numbers in the shape of one.

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::format::{Case, ordinal, plain, quoted};

/// What a number format has.
pub mod flag {
    pub const DECIMAL: u32 = 1 << 1;
    pub const ZERO: u32 = 1 << 3;
    pub const BLANK: u32 = 1 << 4;
    pub const SHORT: u32 = 1 << 5;
    pub const SIGN: u32 = 1 << 6;
    pub const BRACKET: u32 = 1 << 7;
    pub const MINUS: u32 = 1 << 8;
    pub const PLUS: u32 = 1 << 9;
    pub const ROMAN: u32 = 1 << 10;
    pub const MULTIPLY: u32 = 1 << 11;
    pub const EXPONENT: u32 = 1 << 14;
}

/// The width of a number in Roman numerals.
const ROMAN_WIDTH: usize = 15;

/// What a part of a number format is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Comma,
    Point,
    LocalPoint,
    Zero,
    Nine,
    Blank,
    Exponent,
    Short,
    Group,
    Currency,
    Minus,
    Plus,
    Bracket,
    Roman(Case),
    AnySign,
    Sign,
    Ordinal(Case),
    Multiply,
    /// `C` and `SP`, that nothing uses.
    Nothing,
    Text(char),
}

/// The names of the parts. One that starts with the name of another goes before it.
const ITEMS: [(&str, Item); 20] = [
    (",", Item::Comma),
    (".", Item::Point),
    ("0", Item::Zero),
    ("9", Item::Nine),
    ("B", Item::Blank),
    ("C", Item::Nothing),
    ("D", Item::LocalPoint),
    ("EEEE", Item::Exponent),
    ("FM", Item::Short),
    ("G", Item::Group),
    ("L", Item::Currency),
    ("MI", Item::Minus),
    ("PL", Item::Plus),
    ("PR", Item::Bracket),
    ("RN", Item::Roman(Case::Upper)),
    ("SG", Item::AnySign),
    ("SP", Item::Nothing),
    ("S", Item::Sign),
    ("TH", Item::Ordinal(Case::Upper)),
    ("V", Item::Multiply),
];

/// Where the sign of the language goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignPlace {
    #[default]
    None,
    Before,
    After,
}

/// A number format.
#[derive(Clone, Debug, Default)]
pub struct Format {
    pub items: Vec<Item>,
    /// The digits before the point.
    pub whole: i32,
    /// The digits after the point.
    pub decimals: i32,
    /// The digits after `V`.
    pub shift: i32,
    pub sign: SignPlace,
    pub flags: u32,
    /// The digits before the first `S`.
    whole_at_sign: i32,
    /// Where the first `0` is, from 1.
    zero_start: i32,
    /// Where the last `0` is, from 1.
    zero_end: i32,
}

#[cold]
fn syntax(message: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

fn find_item(text: &str) -> Option<(Item, usize)> {
    ITEMS.iter().find_map(|(name, item)| {
        if text.starts_with(name) {
            return Some((*item, name.len()));
        }
        let lower = name.to_ascii_lowercase();
        let item = match *item {
            Item::Roman(_) => Item::Roman(Case::Lower),
            Item::Ordinal(_) => Item::Ordinal(Case::Lower),
            item => item,
        };
        text.starts_with(&lower).then_some((item, name.len()))
    })
}

impl Format {
    /// Reads a format.
    pub fn parse(format: &str) -> SqlResult<Format> {
        let (mut this, mut rest) = (Format::default(), format);
        while !rest.is_empty() {
            if let Some((item, length)) = find_item(rest) {
                rest = &rest[length..];
                this.items.push(item);
                this.prepare(item)?;
            } else if let Some(more) = rest.strip_prefix('"') {
                rest = quoted(more, |c| this.items.push(Item::Text(c)));
            } else if let Some((c, more)) = plain(rest) {
                rest = more;
                this.items.push(Item::Text(c));
            }
        }
        Ok(this)
    }

    /// Whether it has any of these flags.
    pub fn has(&self, flags: u32) -> bool {
        self.flags & flags != 0
    }

    fn prepare(&mut self, item: Item) -> SqlResult<()> {
        if self.has(flag::EXPONENT) && item != Item::Exponent {
            return Err(syntax("\"EEEE\" must be the last pattern used"));
        }
        match item {
            Item::Nine => self.nine()?,
            Item::Zero => self.zero()?,
            Item::Blank if self.whole == 0 && self.decimals == 0 && !self.has(flag::ZERO) => {
                self.flags |= flag::BLANK;
            }
            Item::Point | Item::LocalPoint => {
                if self.has(flag::DECIMAL) {
                    return Err(syntax("multiple decimal points"));
                }
                if self.has(flag::MULTIPLY) {
                    return Err(syntax("cannot use \"V\" and decimal point together"));
                }
                self.flags |= flag::DECIMAL;
            }
            Item::Short => self.flags |= flag::SHORT,
            Item::Sign => self.sign()?,
            Item::Minus => self.simple_sign("MI", flag::MINUS)?,
            Item::Plus => self.simple_sign("PL", flag::PLUS)?,
            Item::AnySign => self.simple_sign("SG", flag::MINUS | flag::PLUS)?,
            Item::Bracket => {
                if self.has(flag::SIGN | flag::PLUS | flag::MINUS) {
                    return Err(syntax(
                        "cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together",
                    ));
                }
                self.flags |= flag::BRACKET;
            }
            Item::Roman(_) => {
                if self.has(flag::ROMAN) {
                    return Err(syntax("cannot use \"RN\" twice"));
                }
                self.flags |= flag::ROMAN;
            }
            Item::Multiply => {
                if self.has(flag::DECIMAL) {
                    return Err(syntax("cannot use \"V\" and decimal point together"));
                }
                self.flags |= flag::MULTIPLY;
            }
            Item::Exponent => self.exponent()?,
            _ => {}
        }
        if self.has(flag::ROMAN) && self.has(!(flag::ROMAN | flag::SHORT)) {
            return Err(syntax("\"RN\" is incompatible with other formats")
                .detail("\"RN\" may only be used together with \"FM\"."));
        }
        Ok(())
    }

    fn nine(&mut self) -> SqlResult<()> {
        if self.has(flag::BRACKET) {
            return Err(syntax("\"9\" must be ahead of \"PR\""));
        }
        if self.has(flag::MULTIPLY) {
            self.shift += 1;
        } else if self.has(flag::DECIMAL) {
            self.decimals += 1;
        } else {
            self.whole += 1;
        }
        Ok(())
    }

    fn zero(&mut self) -> SqlResult<()> {
        if self.has(flag::BRACKET) {
            return Err(syntax("\"0\" must be ahead of \"PR\""));
        }
        if self.has(flag::DECIMAL) {
            self.decimals += 1;
        } else {
            if !self.has(flag::ZERO) {
                self.flags |= flag::ZERO;
                self.zero_start = self.whole + 1;
            }
            self.whole += 1;
        }
        self.zero_end = self.whole + self.decimals;
        Ok(())
    }

    fn sign(&mut self) -> SqlResult<()> {
        if self.has(flag::SIGN) {
            return Err(syntax("cannot use \"S\" twice"));
        }
        if self.has(flag::PLUS | flag::MINUS | flag::BRACKET) {
            return Err(syntax("cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together"));
        }
        self.flags |= flag::SIGN;
        if self.has(flag::DECIMAL) {
            self.sign = SignPlace::After;
        } else {
            (self.sign, self.whole_at_sign) = (SignPlace::Before, self.whole);
        }
        Ok(())
    }

    fn simple_sign(&mut self, name: &str, flags: u32) -> SqlResult<()> {
        if self.has(flag::SIGN) {
            return Err(syntax(&format!("cannot use \"S\" and \"{name}\" together")));
        }
        self.flags |= flags;
        Ok(())
    }

    fn exponent(&mut self) -> SqlResult<()> {
        if self.has(flag::EXPONENT) {
            return Err(syntax("cannot use \"EEEE\" twice"));
        }
        let others = flag::BLANK
            | flag::SHORT
            | flag::SIGN
            | flag::BRACKET
            | flag::MINUS
            | flag::PLUS
            | flag::ROMAN
            | flag::MULTIPLY;
        if self.has(others) {
            return Err(syntax("\"EEEE\" is incompatible with other formats").detail(
                "\"EEEE\" may only be used together with digit and decimal point patterns.",
            ));
        }
        self.flags |= flag::EXPONENT;
        Ok(())
    }
}

/// The digits of a number that a format takes.
pub struct Digits {
    /// The digits and the point, without the sign.
    pub text: String,
    /// The places of the format that the number leaves free before it.
    pub spaces: i32,
    pub is_negative: bool,
}

impl Digits {
    /// The digits of a number from its text. One that is too long is all marks.
    pub fn of(text: &str, format: &Format) -> Digits {
        let (is_negative, text) = match text.strip_prefix('-') {
            Some(text) => (true, text),
            None => (false, text),
        };
        let length = text.find('.').unwrap_or(text.len());
        let spaces = format.whole - length as i32;
        if spaces >= 0 {
            return Digits { text: text.to_owned(), spaces, is_negative };
        }
        let (whole, decimals) = (format.whole as usize, format.decimals as usize);
        let text = format!("{}.{}", "#".repeat(whole), "#".repeat(decimals));
        Digits { text, spaces: 0, is_negative }
    }
}

/// The marks of a number that has no exponent.
pub fn no_exponent(format: &Format) -> String {
    let (whole, decimals) = (format.whole as usize, format.decimals as usize);
    format!(" {}.{}", "#".repeat(whole), "#".repeat(decimals + 4))
}

/// A number in Roman numerals.
pub fn to_roman(number: i32) -> String {
    const VALUES: [(i32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    if !(1..=3999).contains(&number) {
        return "#".repeat(ROMAN_WIDTH);
    }
    let (mut left, mut out) = (number, String::new());
    for (value, letters) in VALUES {
        while left >= value {
            out.push_str(letters);
            left -= value;
        }
    }
    out
}

struct Writer<'a> {
    format: &'a Format,
    flags: u32,
    sign: SignPlace,
    number: &'a [u8],
    spaces: i32,
    is_negative: bool,
    /// Where the number is read.
    at: usize,
    out: String,
    is_sign_written: bool,
    count: i32,
    /// How many places of the format were written.
    current: i32,
    is_in_number: bool,
    zero_start: i32,
    /// The last digit that is not a zero to leave out.
    last: Option<usize>,
}

/// A number in the shape of a format.
pub fn write(format: &Format, digits: &Digits) -> SqlResult<String> {
    let mut writer = Writer::new(format, digits);
    for item in &format.items {
        writer.item(*item, &digits.text)?;
    }
    Ok(writer.out)
}

impl<'a> Writer<'a> {
    fn new(format: &'a Format, digits: &'a Digits) -> Writer<'a> {
        let (mut flags, mut sign) = (format.flags, format.sign);
        let is_short = format.has(flag::SHORT);
        let is_sign_written = if format.has(flag::PLUS | flag::MINUS) {
            format.has(flag::MINUS)
        } else {
            if !digits.is_negative && is_short {
                flags &= !flag::BRACKET;
            }
            if sign == SignPlace::Before && format.whole == format.whole_at_sign {
                sign = SignPlace::After;
            }
            !digits.is_negative && is_short && !format.has(flag::SIGN)
        };
        let mut writer = Writer {
            format,
            flags,
            sign,
            number: digits.text.as_bytes(),
            spaces: digits.spaces,
            is_negative: digits.is_negative,
            at: 0,
            out: String::new(),
            is_sign_written,
            count: format.decimals + format.whole - 1,
            current: 0,
            is_in_number: false,
            zero_start: (format.zero_start - 1).max(0),
            last: None,
        };
        if is_short && format.has(flag::DECIMAL) {
            writer.last = writer.last_digit();
        }
        if !is_sign_written && writer.spaces == 0 {
            writer.count += 1;
        }
        writer
    }

    fn has(&self, flags: u32) -> bool {
        self.flags & flags != 0
    }

    /// The last decimal that is not zero, or that a `0` of the format asks for. It is the point without decimals.
    fn last_digit(&self) -> Option<usize> {
        let point = self.number.iter().position(|b| *b == b'.')?;
        let last = self.number.iter().rposition(|b| *b != b'0')?.max(point);
        let zeros = self.format.zero_end - self.spaces;
        if zeros <= 0 {
            return Some(last);
        }
        Some(last.max((self.number.len() - 1).min(zeros as usize)))
    }

    fn is_last_point(&self) -> bool {
        self.last.is_some_and(|at| self.number.get(at) == Some(&b'.'))
    }

    /// Whether the number has a zero before its point that is not shown.
    fn is_hidden_zero(&self) -> bool {
        !self.has(flag::ZERO)
            && self.at == 0
            && self.number.first() == Some(&b'0')
            && self.format.decimals != 0
    }

    fn sign_mark(&self) -> char {
        if self.is_negative { '-' } else { '+' }
    }

    /// A space, unless the format does not want them.
    fn space(&mut self) {
        if !self.has(flag::SHORT) {
            self.out.push(' ');
        }
    }

    fn put_sign(&mut self) {
        if self.has(flag::SIGN) {
            if self.sign == SignPlace::Before {
                self.out.push(self.sign_mark());
                self.is_sign_written = true;
            }
            return;
        }
        if self.has(flag::BRACKET) {
            self.out.push(if self.is_negative { '<' } else { ' ' });
        } else if self.is_negative {
            self.out.push('-');
        } else {
            self.space();
        }
        self.is_sign_written = true;
    }

    fn digit(&mut self, item: Item) {
        if self.has(flag::ROMAN) {
            return;
        }
        self.is_in_number = false;
        let is_before = self.current < self.spaces;
        let is_zero = self.has(flag::ZERO);
        let starts = !is_before || (is_zero && self.zero_start == self.current);
        if !self.is_sign_written && starts && (!self.is_hidden_zero() || self.is_last_point()) {
            self.put_sign();
        }
        if is_before && !(is_zero && self.zero_start <= self.current) {
            self.space();
        } else if is_before {
            self.out.push('0');
            self.is_in_number = true;
        } else {
            self.next_digit(item);
        }
        let is_decimal = i32::from(self.has(flag::DECIMAL));
        let mut end = self.count + i32::from(self.spaces != 0) + is_decimal;
        if self.last == Some(self.at) {
            end = self.current;
        }
        if self.current + 1 == end {
            if self.is_sign_written && self.has(flag::BRACKET) {
                self.out.push(if self.is_negative { '>' } else { ' ' });
            } else if self.has(flag::SIGN) && self.sign == SignPlace::After {
                self.out.push(self.sign_mark());
            }
        }
        self.current += 1;
    }

    /// Writes the next digit of the number, or its point.
    fn next_digit(&mut self, item: Item) {
        let Some(&digit) = self.number.get(self.at) else {
            // Past its end only a `0` of the format would show something, and there is nothing.
            return;
        };
        let is_past = self.last.is_some_and(|last| self.at > last) && item != Item::Zero;
        if digit == b'.' {
            if !self.is_last_point() || self.has(flag::SHORT) {
                self.out.push('.');
            }
        } else if is_past {
        } else if self.is_hidden_zero() {
            if !self.has(flag::SHORT) {
                self.out.push(' ');
            } else if self.is_last_point() {
                self.out.push('0');
            }
        } else {
            self.out.push(char::from(digit));
            self.is_in_number = true;
        }
        self.at += 1;
    }

    fn item(&mut self, item: Item, number: &str) -> SqlResult<()> {
        match item {
            Item::Nine | Item::Zero | Item::Point | Item::LocalPoint => self.digit(item),
            Item::Comma | Item::Group if self.is_in_number => self.out.push(','),
            Item::Comma | Item::Group => self.space(),
            Item::Currency => self.out.push(' '),
            Item::Roman(case) => {
                let lower = number.to_ascii_lowercase();
                let roman = if case == Case::Lower { &lower } else { number };
                let width = if self.has(flag::SHORT) { 0 } else { ROMAN_WIDTH };
                self.out.push_str(&format!("{roman:>width$}"));
            }
            Item::Ordinal(case) => {
                let has_none = self.has(flag::ROMAN | flag::DECIMAL) || self.is_negative;
                if !has_none && !number.starts_with('#') {
                    self.out.push_str(ordinal(number, case)?);
                }
            }
            Item::Minus if self.is_negative => self.out.push('-'),
            Item::Plus if !self.is_negative => self.out.push('+'),
            Item::Minus | Item::Plus => self.space(),
            Item::AnySign => self.out.push(self.sign_mark()),
            Item::Text(c) => self.out.push(c),
            _ => {}
        }
        Ok(())
    }
}
