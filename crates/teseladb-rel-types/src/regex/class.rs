//! Translated from regex/regc_locale.c, regex/regc_pg_locale.c and regex/regc_cvec.c of the reference (see NOTICE): sets of
//! characters, their classes and their names.

use super::color::MAX_SIMPLE;
use super::{Code, Re};
use crate::collation::{Class, Letters, Locale};

/// The classes of a bracket expression, in the order of their names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CharClass {
    Alnum,
    Alpha,
    Ascii,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
    Word,
}

/// How many classes there are.
pub const CLASSES: usize = 14;

const NAMES: [(&str, CharClass); CLASSES] = [
    ("alnum", CharClass::Alnum),
    ("alpha", CharClass::Alpha),
    ("ascii", CharClass::Ascii),
    ("blank", CharClass::Blank),
    ("cntrl", CharClass::Cntrl),
    ("digit", CharClass::Digit),
    ("graph", CharClass::Graph),
    ("lower", CharClass::Lower),
    ("print", CharClass::Print),
    ("punct", CharClass::Punct),
    ("space", CharClass::Space),
    ("upper", CharClass::Upper),
    ("xdigit", CharClass::Xdigit),
    ("word", CharClass::Word),
];

/// Every class, in order.
pub fn all() -> impl Iterator<Item = CharClass> {
    NAMES.iter().map(|(_, class)| *class)
}

impl CharClass {
    /// The class of the locale, for those that depend on it.
    fn of_locale(self) -> Option<Class> {
        Some(match self {
            CharClass::Alnum => Class::Alnum,
            CharClass::Alpha => Class::Alpha,
            CharClass::Digit => Class::Digit,
            CharClass::Graph => Class::Graph,
            CharClass::Lower => Class::Lower,
            CharClass::Print => Class::Print,
            CharClass::Punct => Class::Punct,
            CharClass::Space => Class::Space,
            CharClass::Upper => Class::Upper,
            CharClass::Word => Class::Word,
            CharClass::Ascii | CharClass::Blank | CharClass::Cntrl | CharClass::Xdigit => {
                return None;
            }
        })
    }

    /// Whether a character is in a class that depends on the locale.
    pub fn has(self, locale: &Locale, c: u32) -> bool {
        self.of_locale().is_some_and(|class| locale.is(c, class))
    }
}

/// A set of characters. If it is a class of the locale, `chars` and `ranges` only have those up to `MAX_SIMPLE`.
#[derive(Default, Debug)]
pub struct CharSet {
    pub chars: Vec<u32>,
    pub ranges: Vec<(u32, u32)>,
    pub class: Option<CharClass>,
}

impl CharSet {
    fn of(chars: &[u32], ranges: &[(u32, u32)]) -> CharSet {
        CharSet { chars: chars.to_vec(), ranges: ranges.to_vec(), class: None }
    }
}

/// The names of the characters from 0 to 31, 127 and the marks, by their character.
const ELEMENTS: &[(&str, u8)] = &[
    ("NUL", 0),
    ("SOH", 1),
    ("STX", 2),
    ("ETX", 3),
    ("EOT", 4),
    ("ENQ", 5),
    ("ACK", 6),
    ("BEL", 7),
    ("alert", 7),
    ("BS", 8),
    ("backspace", 8),
    ("HT", 9),
    ("tab", 9),
    ("LF", 10),
    ("newline", 10),
    ("VT", 11),
    ("vertical-tab", 11),
    ("FF", 12),
    ("form-feed", 12),
    ("CR", 13),
    ("carriage-return", 13),
    ("SO", 14),
    ("SI", 15),
    ("DLE", 16),
    ("DC1", 17),
    ("DC2", 18),
    ("DC3", 19),
    ("DC4", 20),
    ("NAK", 21),
    ("SYN", 22),
    ("ETB", 23),
    ("CAN", 24),
    ("EM", 25),
    ("SUB", 26),
    ("ESC", 27),
    ("IS4", 28),
    ("FS", 28),
    ("IS3", 29),
    ("GS", 29),
    ("IS2", 30),
    ("RS", 30),
    ("IS1", 31),
    ("US", 31),
    ("space", b' '),
    ("exclamation-mark", b'!'),
    ("quotation-mark", b'"'),
    ("number-sign", b'#'),
    ("dollar-sign", b'$'),
    ("percent-sign", b'%'),
    ("ampersand", b'&'),
    ("apostrophe", b'\''),
    ("left-parenthesis", b'('),
    ("right-parenthesis", b')'),
    ("asterisk", b'*'),
    ("plus-sign", b'+'),
    ("comma", b','),
    ("hyphen", b'-'),
    ("hyphen-minus", b'-'),
    ("period", b'.'),
    ("full-stop", b'.'),
    ("slash", b'/'),
    ("solidus", b'/'),
    ("zero", b'0'),
    ("one", b'1'),
    ("two", b'2'),
    ("three", b'3'),
    ("four", b'4'),
    ("five", b'5'),
    ("six", b'6'),
    ("seven", b'7'),
    ("eight", b'8'),
    ("nine", b'9'),
    ("colon", b':'),
    ("semicolon", b';'),
    ("less-than-sign", b'<'),
    ("equals-sign", b'='),
    ("greater-than-sign", b'>'),
    ("question-mark", b'?'),
    ("commercial-at", b'@'),
    ("left-square-bracket", b'['),
    ("backslash", b'\\'),
    ("reverse-solidus", b'\\'),
    ("right-square-bracket", b']'),
    ("circumflex", b'^'),
    ("circumflex-accent", b'^'),
    ("underscore", b'_'),
    ("low-line", b'_'),
    ("grave-accent", b'`'),
    ("left-brace", b'{'),
    ("left-curly-bracket", b'{'),
    ("vertical-line", b'|'),
    ("right-brace", b'}'),
    ("right-curly-bracket", b'}'),
    ("tilde", b'~'),
    ("DEL", 127),
];

fn is_name(name: &str, given: &[u32]) -> bool {
    name.len() == given.len() && name.bytes().map(u32::from).eq(given.iter().copied())
}

/// The character of a collating element, by itself or by its name.
pub fn element(given: &[u32]) -> Re<u32> {
    if let [c] = given {
        return Ok(*c);
    }
    let found = ELEMENTS.iter().find(|(name, _)| is_name(name, given));
    found.map(|(_, c)| u32::from(*c)).ok_or(Code::Collate.into())
}

/// The class with a name.
pub fn by_name(given: &[u32]) -> Re<CharClass> {
    let found = NAMES.iter().find(|(name, _)| is_name(name, given));
    found.map(|(_, class)| *class).ok_or(Code::Ctype.into())
}

/// The most characters out of a range that a range without case can add.
const MAX_CASES: usize = 100_000;

/// The characters from `a` to `b`, with their other case if `cases`.
pub fn range(locale: &Locale, a: u32, b: u32, cases: bool) -> Re<CharSet> {
    if a > b {
        return Err(Code::Range.into());
    }
    let mut set = CharSet::of(&[], &[(a, b)]);
    if !cases {
        return Ok(set);
    }
    let most = (b as usize - a as usize + 1).min(MAX_CASES);
    // No character over the last one of Unicode has a case.
    for c in a..=b.min(char::MAX as u32) {
        for other in [locale.lower_char(c), locale.upper_char(c)] {
            if other != c && !(a..=b).contains(&other) {
                if set.chars.len() >= most {
                    return Err(Code::TooBig.into());
                }
                set.chars.push(other);
            }
        }
    }
    Ok(set)
}

/// A character in both cases.
pub fn both_cases(locale: &Locale, c: u32) -> CharSet {
    let (lower, upper) = (locale.lower_char(c), locale.upper_char(c));
    if lower == upper { CharSet::of(&[lower], &[]) } else { CharSet::of(&[lower, upper], &[]) }
}

/// The characters equivalent to one, which is itself in every locale.
pub fn equivalent(locale: &Locale, c: u32, cases: bool) -> CharSet {
    if cases { both_cases(locale, c) } else { CharSet::of(&[c], &[]) }
}

/// The characters of a class.
pub fn members(locale: &Locale, class: CharClass, cases: bool) -> CharSet {
    let class = match class {
        CharClass::Lower | CharClass::Upper if cases => CharClass::Alpha,
        class => class,
    };
    match class {
        CharClass::Ascii => return CharSet::of(&[], &[(0, 0x7f)]),
        CharClass::Blank => return CharSet::of(&[9, 32], &[]),
        CharClass::Cntrl => return CharSet::of(&[], &[(0, 0x1f), (0x7f, 0x9f)]),
        CharClass::Xdigit => {
            let range = |a: u8, b: u8| (u32::from(a), u32::from(b));
            return CharSet::of(&[], &[range(b'0', b'9'), range(b'a', b'f'), range(b'A', b'F')]);
        }
        _ => {}
    }
    let is_c = locale.letters == Letters::C;
    let last = if is_c { 127 } else { MAX_SIMPLE };
    let mut set = CharSet { class: (!is_c).then_some(class), ..CharSet::default() };
    let mut first = None;
    for c in 0..=last + 1 {
        if c <= last && class.has(locale, c) {
            first.get_or_insert(c);
        } else if let Some(from) = first.take() {
            if from + 1 == c {
                set.chars.push(from);
            } else {
                set.ranges.push((from, c - 1));
            }
        }
    }
    set
}
