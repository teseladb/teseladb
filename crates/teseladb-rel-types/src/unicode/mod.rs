//! Translated from common/unicode_category.c and common/unicode_case.c of the reference (see NOTICE): the properties of
//! the characters and their case, for the built-in provider (029 FR-004).

pub mod functions;
pub mod normalize;

use crate::generated::unicode as data;

pub use data::VERSION;

/// The general categories, by their number in the tables.
#[allow(missing_docs)]
pub mod category {
    pub const UNASSIGNED: u8 = 0;
    pub const UPPERCASE_LETTER: u8 = 1;
    pub const LOWERCASE_LETTER: u8 = 2;
    pub const TITLECASE_LETTER: u8 = 3;
    pub const OTHER_LETTER: u8 = 5;
    pub const NONSPACING_MARK: u8 = 6;
    pub const SPACING_MARK: u8 = 8;
    pub const DECIMAL_NUMBER: u8 = 9;
    pub const SPACE_SEPARATOR: u8 = 12;
    pub const PARAGRAPH_SEPARATOR: u8 = 14;
    pub const CONTROL: u8 = 15;
    pub const FORMAT: u8 = 16;
    pub const SURROGATE: u8 = 18;
    pub const DASH_PUNCTUATION: u8 = 19;
    pub const CONNECTOR_PUNCTUATION: u8 = 22;
    pub const OTHER_PUNCTUATION: u8 = 23;
    pub const MATH_SYMBOL: u8 = 24;
    pub const OTHER_SYMBOL: u8 = 27;
    pub const INITIAL_PUNCTUATION: u8 = 28;
    pub const FINAL_PUNCTUATION: u8 = 29;
}
use category as c;

/// The general category of a character.
pub fn category(code: u32) -> u8 {
    let at = data::CATEGORIES.partition_point(|(_, last, _)| *last < code);
    data::CATEGORIES.get(at).filter(|(first, ..)| *first <= code).map_or(c::UNASSIGNED, |r| r.2)
}

fn within(ranges: &[(u32, u32)], code: u32) -> bool {
    let at = ranges.partition_point(|(_, last)| *last < code);
    ranges.get(at).is_some_and(|(first, _)| *first <= code)
}

/// Whether a character is a letter or behaves as one.
pub fn is_alpha(code: u32) -> bool {
    within(data::ALPHABETIC, code)
}

/// Whether it is upper case.
pub fn is_upper(code: u32) -> bool {
    within(data::UPPERCASE, code)
}

/// Whether it is lower case.
pub fn is_lower(code: u32) -> bool {
    within(data::LOWERCASE, code)
}

/// Whether it has case.
pub fn is_cased(code: u32) -> bool {
    category(code) == c::TITLECASE_LETTER || is_lower(code) || is_upper(code)
}

fn is_case_ignorable(code: u32) -> bool {
    within(data::CASE_IGNORABLE, code)
}

/// Whether it is a space.
pub fn is_space(code: u32) -> bool {
    within(data::WHITE_SPACE, code)
}

/// Whether it is a digit; with `posix`, only the ten of ASCII.
pub fn is_digit(code: u32, posix: bool) -> bool {
    if posix { (0x30..=0x39).contains(&code) } else { category(code) == c::DECIMAL_NUMBER }
}

/// Whether it is a letter or a digit.
pub fn is_alnum(code: u32, posix: bool) -> bool {
    is_alpha(code) || is_digit(code, posix)
}

/// Whether it leaves ink.
pub fn is_graph(code: u32) -> bool {
    !matches!(category(code), c::CONTROL | c::SURROGATE | c::UNASSIGNED) && !is_space(code)
}

/// Whether it is printed.
pub fn is_print(code: u32) -> bool {
    let blank = code == 9 || category(code) == c::SPACE_SEPARATOR;
    category(code) != c::CONTROL && (is_graph(code) || blank)
}

/// Whether a category is of punctuation.
pub fn is_punctuation(category: u8) -> bool {
    matches!(
        category,
        c::DASH_PUNCTUATION..=c::OTHER_PUNCTUATION | c::INITIAL_PUNCTUATION | c::FINAL_PUNCTUATION
    )
}

/// Whether it is punctuation; with `posix`, also a symbol.
pub fn is_punct(code: u32, posix: bool) -> bool {
    let category = category(code);
    let symbol = matches!(category, c::MATH_SYMBOL..=c::OTHER_SYMBOL);
    if posix {
        !is_alpha(code) && (is_punctuation(category) || symbol)
    } else {
        is_punctuation(category)
    }
}

/// Whether it is a hexadecimal digit.
pub fn is_xdigit(code: u32, posix: bool) -> bool {
    if posix {
        return char::from_u32(code).is_some_and(|c| c.is_ascii_hexdigit());
    }
    category(code) == c::DECIMAL_NUMBER || within(data::HEX_DIGIT, code)
}

/// A case to turn a text into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Case {
    Lower = 0,
    Title = 1,
    Upper = 2,
    Fold = 3,
}

fn case_entry(code: u32) -> Option<&'static (u32, [u32; 4], u8)> {
    data::CASE_MAP.binary_search_by_key(&code, |e| e.0).ok().map(|i| &data::CASE_MAP[i])
}

/// The one character this one is in a case.
pub fn simple_case(code: u32, case: Case) -> u32 {
    case_entry(code).map(|e| e.1[case as usize]).filter(|c| *c != 0).unwrap_or(code)
}

/// Whether the sigma at `at` ends a word: a letter with case goes before it and none after it.
fn final_sigma(text: &str, at: usize) -> bool {
    let first = |chars: &mut dyn Iterator<Item = char>| {
        chars.map(u32::from).find(|c| !is_case_ignorable(*c)).is_some_and(is_cased)
    };
    let after = text[at..].chars().next().map_or(0, char::len_utf8) + at;
    first(&mut text[..at].chars().rev()) && !first(&mut text[after..].chars())
}

fn push(out: &mut String, code: u32) {
    out.extend(char::from_u32(code));
}

/// Adds the character at `at` in a case. `full` lets it be several.
fn convert_char(out: &mut String, text: &str, at: usize, c: char, case: Case, full: bool) {
    let Some((_, simple, special)) = case_entry(c.into()) else { return out.push(c) };
    let (of_sigma, special) = &data::SPECIAL_CASE[usize::from(if full { *special } else { 0 })];
    if special[0][0] != 0 && (!of_sigma || final_sigma(text, at)) {
        special[case as usize].iter().take_while(|c| **c != 0).for_each(|c| push(out, *c));
    } else {
        push(out, simple[case as usize]);
    }
}

/// A text in lower, upper or folded case.
pub fn convert_case(text: &str, case: Case, full: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        convert_char(&mut out, text, at, c, case, full);
    }
    out
}

/// A text with the first character of each word in title case, and in upper case without `full`. `starts` says whether a
/// word starts at the character, given the one before.
pub fn convert_title(
    text: &str,
    full: bool,
    mut starts: impl FnMut(usize, Option<char>, char) -> bool,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = None;
    for (at, c) in text.char_indices() {
        let case = match starts(at, previous, c) {
            true if full => Case::Title,
            true => Case::Upper,
            false => Case::Lower,
        };
        convert_char(&mut out, text, at, c, case, full);
        previous = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_come_from_the_tables() {
        assert!(is_alpha('ñ'.into()) && is_upper('Ñ'.into()) && !is_alpha('1'.into()));
        assert!(is_digit('٣'.into(), false) && !is_digit('٣'.into(), true));
        assert!(is_punct('+'.into(), true) && !is_punct('+'.into(), false));
        assert_eq!(category(0x378), c::UNASSIGNED);
        assert!(is_space(0xa0) && !is_graph(0xa0) && is_print(0x20) && !is_print(0x0a));
    }

    #[test]
    fn full_case_can_be_several_characters() {
        assert_eq!(convert_case("ñandú ÿ ǆ", Case::Upper, false), "ÑANDÚ Ÿ Ǆ");
        assert_eq!(simple_case(0x1e943, Case::Upper), 0x1e921);
        assert_eq!(convert_case("Straße ΑΣ", Case::Lower, true), "straße ας");
        assert_eq!(convert_case("Straße ΑΣ", Case::Lower, false), "straße ασ");
        assert_eq!(convert_case("Straße", Case::Upper, true), "STRASSE");
        assert_eq!(convert_case("Straße", Case::Upper, false), "STRAßE");
        assert_eq!(convert_case("Straße", Case::Fold, true), "strasse");
    }
}
