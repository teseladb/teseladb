//! Numbers read with a format.

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::numbers::{Format, Item, flag};
use crate::numutils::is_space;

/// The longest number in Roman numerals.
const MAX_ROMAN: usize = 15;
/// What a number can have.
const DATA: &[u8] = b"0123456789.,+-";

/// What a format reads.
pub struct Number {
    /// The number for the input function of `numeric`.
    pub text: String,
    /// The digits before the point that its type has.
    pub whole: i32,
    /// The digits after it.
    pub decimals: i32,
}

struct Reader<'a> {
    format: &'a Format,
    input: &'a [u8],
    at: usize,
    /// A space or the sign.
    sign: u8,
    digits: String,
    whole_read: i32,
    decimals_read: i32,
    has_point: bool,
    /// The digits of a number in Roman numerals.
    roman_digits: Option<i32>,
}

/// Reads a number.
pub fn read(format: &Format, input: &str) -> SqlResult<Number> {
    if format.has(flag::EXPONENT) {
        return Err(SqlError::new(
            states::FEATURE_NOT_SUPPORTED,
            "\"EEEE\" not supported for input",
        ));
    }
    let mut reader = Reader {
        format,
        input: input.as_bytes(),
        at: 0,
        sign: b' ',
        digits: String::new(),
        whole_read: 0,
        decimals_read: 0,
        has_point: false,
        roman_digits: None,
    };
    for item in &format.items {
        if reader.is_over() {
            break;
        }
        reader.item(*item)?;
    }
    let digits = reader.digits.strip_suffix('.').unwrap_or(&reader.digits);
    Ok(Number {
        text: format!("{}{digits}", char::from(reader.sign)),
        whole: reader.roman_digits.unwrap_or(format.whole),
        decimals: reader.decimals_read,
    })
}

impl Reader<'_> {
    fn is_over(&self) -> bool {
        self.at >= self.input.len()
    }

    fn next(&self) -> Option<u8> {
        self.input.get(self.at).copied()
    }

    /// Goes to the next character, or to the next byte inside one.
    fn skip_char(&mut self) {
        let length = match self.next() {
            None => 0,
            Some(0xf0..) => 4,
            Some(0xe0..) => 3,
            Some(0xc0..) => 2,
            Some(_) => 1,
        };
        self.at = (self.at + length).min(self.input.len());
    }

    /// Skips what is not of a number, up to some characters.
    fn skip_others(&mut self, count: usize) {
        for _ in 0..count {
            if self.next().is_none_or(|b| DATA.contains(&b)) {
                return;
            }
            self.skip_char();
        }
    }

    fn item(&mut self, item: Item) -> SqlResult<()> {
        let next = self.next();
        match item {
            Item::Nine | Item::Zero | Item::Point | Item::LocalPoint => {
                self.digit(matches!(item, Item::Nine | Item::Zero));
                self.at += 1;
            }
            // Nothing says that the number started, so a format without spaces never takes them.
            Item::Comma | Item::Group => {
                if !self.format.has(flag::SHORT) && next == Some(b',') {
                    self.at += 1;
                }
            }
            Item::Currency => self.skip_others(1),
            Item::Ordinal(_) => {
                if !self.format.has(flag::ROMAN | flag::DECIMAL) {
                    self.skip_others(2);
                }
            }
            Item::Minus | Item::Plus | Item::AnySign => match next {
                Some(sign @ b'-') if item != Item::Plus => self.take_sign(sign),
                Some(sign @ b'+') if item != Item::Minus => self.take_sign(sign),
                _ => self.skip_others(1),
            },
            Item::Roman(_) => {
                let number = self.roman().ok_or_else(|| {
                    SqlError::new(states::INVALID_TEXT_REPRESENTATION, "invalid Roman numeral")
                })?;
                let text = number.to_string();
                self.roman_digits = Some(text.len() as i32);
                self.digits.push_str(&text);
            }
            Item::Text(_) => self.skip_char(),
            _ => {}
        }
        Ok(())
    }

    fn take_sign(&mut self, sign: u8) {
        self.sign = sign;
        self.at += 1;
    }

    fn read_any(&self) -> bool {
        self.whole_read + self.decimals_read > 0
    }

    /// Reads a digit, a point or a sign, and stays on its last byte.
    fn digit(&mut self, is_digit: bool) {
        if self.next() == Some(b' ') {
            self.at += 1;
        }
        let Some(next) = self.next() else { return };
        if self.sign == b' ' && is_digit && !self.read_any() {
            if next == b'-' || (next == b'<' && self.format.has(flag::BRACKET)) {
                self.take_sign(b'-');
            } else if next == b'+' {
                self.take_sign(b'+');
            }
        }
        let Some(next) = self.next() else { return };
        let mut is_read = false;
        if next.is_ascii_digit() {
            if self.has_point && self.decimals_read == self.format.decimals {
                return;
            }
            self.digits.push(char::from(next));
            *(if self.has_point { &mut self.decimals_read } else { &mut self.whole_read }) += 1;
            is_read = true;
        } else if self.format.has(flag::DECIMAL) && !self.has_point && next == b'.' {
            self.digits.push('.');
            (self.has_point, is_read) = (true, true);
        }
        if self.sign == b' ' && self.read_any() {
            self.sign_after(is_read);
        }
    }

    /// Reads the sign that follows the number.
    fn sign_after(&mut self, is_read: bool) {
        if self.format.has(flag::SIGN) {
            let after = self.input.get(self.at + 1).copied();
            if let (true, Some(sign @ (b'-' | b'+'))) = (is_read, after) {
                self.take_sign(sign);
            }
        } else if !is_read
            && self.format.has(flag::PLUS | flag::MINUS)
            && let Some(sign @ (b'-' | b'+')) = self.next()
        {
            self.sign = sign;
        }
    }

    /// A number in Roman numerals, if it is well written.
    fn roman(&mut self) -> Option<i32> {
        while self.next().is_some_and(is_space) {
            self.at += 1;
        }
        let mut letters = vec![];
        while let Some(letter) = self.next().map(|b| b.to_ascii_uppercase()) {
            let value = roman_value(letter);
            if value == 0 || letters.len() == MAX_ROMAN {
                break;
            }
            letters.push((letter, value));
            self.at += 1;
        }
        if letters.is_empty() {
            return None;
        }
        roman_number(&letters)
    }
}

fn roman_value(letter: u8) -> i32 {
    match letter {
        b'I' => 1,
        b'V' => 5,
        b'X' => 10,
        b'L' => 50,
        b'C' => 100,
        b'D' => 500,
        b'M' => 1000,
        _ => 0,
    }
}

/// The value of letters that follow the rules: one of 5, 50 or 500 goes once, the others three times together at most, and
/// one that takes from the next one has to be the one before in its order.
fn roman_number(letters: &[(u8, i32)]) -> Option<i32> {
    let (mut result, mut repeated, mut at) = (0, 1, 0);
    // The letters that go once, and the last one that took from another.
    let mut once: Vec<i32> = vec![];
    let mut taken = i32::MAX;
    while let Some(&(letter, value)) = letters.get(at) {
        if value >= taken || once.iter().any(|o| value >= *o) {
            return None;
        }
        if matches!(letter, b'V' | b'L' | b'D') {
            once.push(value);
        }
        at += 1;
        let Some(&(next, next_value)) = letters.get(at) else {
            return Some(result + value);
        };
        if value < next_value {
            let is_pair = matches!(
                (letter, next),
                (b'I', b'V' | b'X') | (b'X', b'L' | b'C') | (b'C', b'D' | b'M')
            );
            if !is_pair || repeated > 1 || once.iter().any(|o| next_value >= *o) {
                return None;
            }
            if matches!(next, b'V' | b'L' | b'D') {
                once.push(next_value);
            }
            at += 1;
            (repeated, taken) = (1, value);
            result += next_value - value;
            continue;
        }
        repeated = if letter == next { repeated + 1 } else { 1 };
        if repeated > 3 {
            return None;
        }
        result += value;
    }
    Some(result)
}
