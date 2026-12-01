//! A LIKE pattern compared with a text: `%` is any run of characters, `_` is any one character, and a backslash
//! makes the character after it stand for itself.
//!
//! The pattern is cut at its `%` into segments of characters and `_`. The first segment must be the start of the
//! text and the last its end; each one between them is looked for from where the one before ended, and the first
//! place it is found at is as good as any later one. Without regard to case, two letters are the same when they
//! fold to the same letter.

use super::search::{Prepared, find_byte};

/// What a place of a segment takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// This character, folded when the pattern is without regard to case.
    Char(char),
    /// Any one character.
    Any,
}

/// What is between two `%` of a pattern, or before the first or after the last.
#[derive(Debug, Clone)]
struct Segment {
    units: Vec<Unit>,
    /// The `_` the segment starts with.
    lead: usize,
    /// The bytes of the characters that follow them, up to the next `_`: what a segment between two `%` is
    /// looked for by. Without regard to case it is there only when those characters are ASCII.
    anchor: Vec<u8>,
    /// The units the anchor stands for.
    anchor_units: usize,
    prepared: Prepared,
    /// Whether the anchor has a letter that a character past ASCII folds to.
    has_relatives: bool,
    /// Whether the segment has no `_` and its anchor is all of it: it is then compared as bytes.
    literal: bool,
}

/// A LIKE pattern made ready to be compared with many texts.
#[derive(Debug, Clone)]
pub(crate) struct LikePattern {
    /// What is between the `%` of the pattern: one segment more than it has `%`.
    segments: Vec<Segment>,
    folded: bool,
    /// The fewest and the most bytes a text the pattern describes has. A `%` leaves the most without a bound.
    bytes: (usize, usize),
}

/// The most bytes of a character in UTF-8.
const CHAR_BYTES: usize = 4;

/// The fewest and the most bytes of a character a unit takes. Folded, an ASCII letter is taken by itself in
/// either case and, when it has one, by its relative past ASCII; a letter past ASCII only by letters past it.
fn unit_bytes(unit: Unit, folded: bool) -> (usize, usize) {
    match unit {
        Unit::Any => (1, CHAR_BYTES),
        Unit::Char(letter) if !folded => (letter.len_utf8(), letter.len_utf8()),
        Unit::Char(letter) if letter.is_ascii() => {
            let relative = RELATIVES.iter().find(|(_, small)| char::from(*small) == letter);
            (1, relative.map_or(1, |(relative, _)| relative.len_utf8()))
        }
        Unit::Char(_) => (2, CHAR_BYTES),
    }
}

/// The two characters past ASCII that fold to an ASCII letter: the long s and the Kelvin sign. The first bytes
/// of their UTF-8 are those of `RELATIVE_LEADS`.
const RELATIVES: [(char, u8); 2] = [('\u{17f}', b's'), ('\u{212a}', b'k')];
const RELATIVE_LEADS: [u8; 2] = [0xc5, 0xe2];

impl Segment {
    fn new(units: Vec<Unit>, folded: bool) -> Self {
        let lead = units.iter().take_while(|unit| **unit == Unit::Any).count();
        let run: String = units[lead..]
            .iter()
            .map_while(|unit| match unit {
                Unit::Char(letter) => Some(*letter),
                Unit::Any => None,
            })
            .collect();
        // Folded, bytes are compared in either case of ASCII, which is the fold only of ASCII characters.
        let anchor = if folded && !run.is_ascii() { Vec::new() } else { run.into_bytes() };
        let anchor_units = if anchor.is_empty() {
            0
        } else {
            units[lead..].iter().take_while(|unit| **unit != Unit::Any).count()
        };
        let has_relatives = RELATIVES.iter().any(|(_, letter)| anchor.contains(letter));
        let prepared = Prepared::new(&anchor, folded);
        let literal = !units.is_empty() && anchor_units == units.len();
        Self { units, lead, anchor, anchor_units, prepared, has_relatives, literal }
    }
}

/// The start of the character `chars` characters before a place of a text, when it is not before `floor`. Both
/// places are starts of characters.
fn back(text: &[u8], mut place: usize, chars: usize, floor: usize) -> Option<usize> {
    for _ in 0..chars {
        if place <= floor {
            return None;
        }
        place -= 1;
        // The bytes of a character after its first have their two top bits as `10`.
        while text[place] & 0xc0 == 0x80 {
            place -= 1;
        }
    }
    Some(place)
}

/// The small i without a dot of Turkish and Azeri.
const DOTLESS_I: char = '\u{131}';

/// The one character a mapping gives, or the character itself when it gives several.
fn only(mut mapped: impl Iterator<Item = char>, itself: char) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(one), None) => one,
        _ => itself,
    }
}

/// The letter that stands for a character and for every other that differs from it only in case: its capital
/// made small again, where each of the two steps gives one character. The small sigma at the end of a word, the
/// long s and the Kelvin sign fold so to the letter they are a form of. The dotless i is a letter of its own:
/// its capital is the `I` only in the languages that have it.
pub(crate) fn fold(letter: char) -> char {
    if letter.is_ascii() {
        return letter.to_ascii_lowercase();
    }
    if letter == DOTLESS_I {
        return letter;
    }
    let capital = only(letter.to_uppercase(), letter);
    only(capital.to_lowercase(), capital)
}

impl LikePattern {
    /// Makes a pattern ready. With `folded`, letters are compared without regard to case.
    pub(crate) fn new(pattern: &str, folded: bool) -> Self {
        let mut segments: Vec<Vec<Unit>> = vec![Vec::new()];
        let mut letters = pattern.chars();
        while let Some(letter) = letters.next() {
            let unit = match letter {
                '%' => {
                    segments.push(Vec::new());
                    continue;
                }
                '_' => Unit::Any,
                // A backslash at the end of the pattern is a backslash.
                '\\' => Unit::Char(letters.next().unwrap_or('\\')),
                letter => Unit::Char(letter),
            };
            let unit = match unit {
                Unit::Char(letter) if folded => Unit::Char(fold(letter)),
                unit => unit,
            };
            segments.last_mut().expect("there is always a segment").push(unit);
        }
        let units = || segments.iter().flatten().map(|unit| unit_bytes(*unit, folded));
        let fewest = units().map(|(fewest, _)| fewest).sum();
        let most =
            if segments.len() > 1 { usize::MAX } else { units().map(|(_, most)| most).sum() };
        let segments = segments.into_iter().map(|units| Segment::new(units, folded)).collect();
        Self { segments, folded, bytes: (fewest, most) }
    }

    fn takes(&self, unit: Unit, letter: char) -> bool {
        match unit {
            Unit::Any => true,
            Unit::Char(wanted) => wanted == if self.folded { fold(letter) } else { letter },
        }
    }

    /// Where a segment ends when it is at `start` of the text, which is the start of a character.
    fn ends_from(&self, segment: &[Unit], text: &str, start: usize) -> Option<usize> {
        let mut letters = text[start..].chars();
        let mut end = start;
        for unit in segment {
            let letter = letters.next()?;
            if !self.takes(*unit, letter) {
                return None;
            }
            end += letter.len_utf8();
        }
        Some(end)
    }

    /// Whether a window of a text is a segment that is all literal, when its bytes can tell. Folded, they are
    /// compared from the end of the window that is fixed in the text, its start or with `backwards` its end,
    /// up to the first byte past ASCII: a character there may fold to a letter of the segment, and an ASCII
    /// byte before it that is another letter already says no.
    #[inline]
    fn is_literal_at(&self, segment: &Segment, window: &[u8], backwards: bool) -> Option<bool> {
        if !segment.literal {
            return None;
        }
        if !self.folded {
            return Some(window == segment.anchor);
        }
        let verdict = |(byte, wanted): (&u8, &u8)| {
            if !byte.is_ascii() {
                Some(None)
            } else if byte.to_ascii_lowercase() != *wanted {
                Some(Some(false))
            } else {
                None
            }
        };
        let pairs = window.iter().zip(&segment.anchor);
        let settled =
            if backwards { pairs.rev().find_map(verdict) } else { pairs.clone().find_map(verdict) };
        settled.unwrap_or(Some(true))
    }

    /// Where the first segment ends when it is the start of the text.
    fn ends_at_the_start(&self, segment: &Segment, text: &str) -> Option<usize> {
        // A text is never shorter in bytes than the literal it folds to.
        let window = text.as_bytes().get(..segment.anchor.len())?;
        match self.is_literal_at(segment, window, false) {
            Some(same) => same.then_some(window.len()),
            None => self.ends_from(&segment.units, text, 0),
        }
    }

    /// Where the last segment starts when it is the end of the text.
    fn starts_as_the_end(&self, segment: &Segment, text: &str) -> Option<usize> {
        let start = text.len().checked_sub(segment.anchor.len())?;
        match self.is_literal_at(segment, &text.as_bytes()[start..], true) {
            Some(same) => same.then_some(start),
            None => self.starts_at_the_end(&segment.units, text),
        }
    }

    /// Where a segment starts when it is the end of the text.
    fn starts_at_the_end(&self, segment: &[Unit], text: &str) -> Option<usize> {
        let mut letters = text.chars().rev();
        let mut start = text.len();
        for unit in segment.iter().rev() {
            let letter = letters.next()?;
            if !self.takes(*unit, letter) {
                return None;
            }
            start -= letter.len_utf8();
        }
        Some(start)
    }

    /// Whether the whole of a text is what the pattern describes.
    pub(crate) fn is_match(&self, text: &str) -> bool {
        if text.len() < self.bytes.0 || text.len() > self.bytes.1 {
            return false;
        }
        let (first, rest) = self.segments.split_first().expect("there is always a segment");
        let Some(mut at) = self.ends_at_the_start(first, text) else { return false };
        let Some((last, between)) = rest.split_last() else {
            // No `%`: the one segment is the whole text.
            return at == text.len();
        };
        let Some(tail) = self.starts_as_the_end(last, text) else { return false };
        // The segments between must fit before the last one starts.
        let body = &text[..tail.max(at)];
        for segment in between {
            match self.ends_first(segment, body, at) {
                Some(end) => at = end,
                None => return false,
            }
        }
        at <= tail
    }

    /// Where a segment ends the first time it is in a text from `at` on, which is the start of a character.
    fn ends_first(&self, segment: &Segment, body: &str, at: usize) -> Option<usize> {
        let bytes = body.as_bytes();
        // Folded, a letter of the anchor may also be a character past ASCII: then the text is walked.
        let by_anchor = !segment.anchor.is_empty()
            && !(self.folded
                && segment.has_relatives
                && RELATIVE_LEADS.iter().any(|lead| find_byte(*lead, &bytes[at..]).is_some()));
        if !by_anchor {
            return body[at..]
                .char_indices()
                .map(|(offset, _)| at + offset)
                .chain(std::iter::once(body.len()))
                .find_map(|start| self.ends_from(&segment.units, body, start));
        }
        // The anchor is whole characters, so it is found only where a character starts. The first place the
        // segment is at is the first place its anchor is at with the rest of the segment around it.
        let after_anchor = &segment.units[segment.lead + segment.anchor_units..];
        let mut from = at;
        loop {
            let found = from + segment.prepared.find(&segment.anchor, &bytes[from..])?;
            if back(bytes, found, segment.lead, at).is_some()
                && let Some(end) = self.ends_from(after_anchor, body, found + segment.anchor.len())
            {
                return Some(end);
            }
            from = found + 1;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{LikePattern, fold};

    fn like(pattern: &str, text: &str) -> bool {
        LikePattern::new(pattern, false).is_match(text)
    }

    fn ilike(pattern: &str, text: &str) -> bool {
        LikePattern::new(pattern, true).is_match(text)
    }

    /// Every character there is. Interpreted, one in a thousand of them and the two that fold into ASCII.
    fn every_character() -> impl Iterator<Item = char> {
        let step = if cfg!(miri) { 1_009 } else { 1 };
        let relatives = super::RELATIVES.map(|(letter, _)| letter);
        let sampled = ('\u{0}'..=char::MAX)
            .step_by(step)
            .filter(move |letter| step == 1 || !relatives.contains(letter));
        let mut all: Vec<char> = sampled.collect();
        if step > 1 {
            all.extend(relatives);
            all.sort_unstable();
        }
        all.into_iter()
    }

    #[test]
    fn a_pattern_without_wildcards_is_the_whole_text() {
        assert!(like("tesela", "tesela"));
        assert!(
            !like("tesela", "teselas") && !like("tesela", "tesel") && !like("tesela", "Tesela")
        );
        assert!(like("", "") && !like("", "a"));
    }

    #[test]
    fn a_run_is_anything_and_one_is_one_character_of_any_width() {
        assert!(
            like("t%a", "tesela") && like("t%a", "ta") && !like("t%a", "t") && !like("t%a", "tab")
        );
        assert!(
            like("%", "")
                && like("%", "anything\nat all")
                && like("%%", "")
                && like("%_%", "x")
                && !like("%_%", "")
        );
        assert!(
            like("a_c", "abc") && like("a_c", "añc") && like("a_c", "a日c") && like("a_c", "a\nc")
        );
        assert!(!like("a_c", "ac") && !like("a_c", "abbc") && !like("_", "") && like("__", "🚀é"));
        assert!(
            like("%la%db", "teseladb")
                && like("%la%db", "ladb")
                && !like("%la%db", "lad")
                && !like("%la%db", "dbla")
        );
        assert!(
            like("te%se%la", "tesela") && !like("te%se%la", "tela") && !like("tes%sela", "tesela")
        );
        assert!(
            like("a%b%a", "abba")
                && !like("a%b%a", "aba_")
                && like("a%a", "aa")
                && !like("a%a", "a")
        );
        assert!(like("%ab_", "abababx") && like("_%_", "ab") && !like("_%_", "a"));
    }

    #[test]
    fn a_segment_between_two_runs_may_be_found_late() {
        assert!(like("%ab%ab%", "xxabyyabzz") && !like("%ab%ab%", "xxabyy"));
        assert!(
            like("%a_c%d", "aXcaYcd") && like("x%aab%y", "xaaaby") && !like("x%aab%y", "xaaay")
        );
        assert!(like("%aaa%", "baaab") && !like("%aaa%", "baab"));
    }

    #[test]
    fn a_backslash_makes_a_wildcard_itself() {
        assert!(like("100\\%", "100%") && !like("100\\%", "1000"));
        assert!(like("a\\_b", "a_b") && !like("a\\_b", "axb"));
        assert!(like("a\\\\b", "a\\b") && like("a\\xb", "axb"));
        assert!(like("end\\", "end\\") && !like("end\\", "end"));
        assert!(like("%\\%%", "50% off") && !like("%\\%%", "50 off"));
    }

    #[test]
    fn without_regard_to_case_letters_fold_to_one() {
        assert!(ilike("TeSeLa", "tesela") && ilike("ñandÚ", "ÑANDú") && !ilike("ñandu", "ÑANDÚ"));
        assert!(ilike("σοφός", "ΣΟΦΌΣ") && ilike("ΣΟΦΌΣ", "σοφός") && ilike("stra_e", "STRAẞE"));
        assert!(ilike("k", "\u{212a}") && ilike("ſ", "S") && ilike("%É%", "café au lait"));
        assert!(ilike("ß", "ẞ") && !ilike("ß", "ss") && !ilike("i", "İ"));
        assert!(!ilike("i", "ı") && !ilike("ı", "I") && ilike("ı", "ı") && ilike("I", "i"));
        assert_eq!(
            (fold('A'), fold('ς'), fold('Σ'), fold('ǅ'), fold('1')),
            ('a', 'σ', 'σ', 'ǆ', '1')
        );
    }
    #[test]
    fn only_two_characters_past_ascii_fold_to_an_ascii_letter() {
        let found: Vec<(char, u8)> = every_character()
            .filter(|letter| !letter.is_ascii() && fold(*letter).is_ascii())
            .map(|letter| (letter, fold(letter) as u8))
            .collect();
        assert_eq!(found, super::RELATIVES);
        for (letter, _) in super::RELATIVES {
            assert!(super::RELATIVE_LEADS.contains(&letter.to_string().as_bytes()[0]));
        }
    }

    #[test]
    fn a_segment_is_found_by_its_literal_run_wherever_its_ones_fall() {
        assert!(
            like("%__ab_c%", "xyabzc")
                && !like("%__ab_c%", "yabzc")
                && like("%__ab_c%", "ab..abzc")
        );
        assert!(
            like("%_é_%_日%", "aéb c日") && !like("%_é_%_日%", "éb c日") && like("%é%é%", "éé")
        );
        assert!(
            like("%ab%ab%ab%", "ababab")
                && !like("%ab%ab%ab%", "ababa")
                && like("x%_%y", "xzy")
                && !like("x%_%y", "xy")
        );
        assert!(like("%aab%", "aaab") && like("%a_a%", "baaa") && !like("%a_a%", "baa"));
        assert!(like("%\u{301}%", "e\u{301}") && !like("%é%", "e\u{301}"));
    }

    #[test]
    fn without_regard_to_case_a_segment_is_found_by_its_ascii_run() {
        assert!(
            ilike("%LOTE fila%", "un lote FILA más") && !ilike("%LOTE fila%", "un lote de filas")
        );
        assert!(
            ilike("%_ote%É%", "Lote café")
                && ilike("%MÁS%", "un lote más")
                && !ilike("%MAS%", "un lote más")
        );
        // A letter of the run may be written with a character past ASCII, and so may the text around it.
        assert!(
            ilike("%task%", "a ta\u{17f}\u{212a} b")
                && ilike("%task%", "é TASK é")
                && !ilike("%task%", "é tas é")
        );
        assert!(
            ilike("%ok%", "\u{212a}o o\u{212a}")
                && ilike("%a`%", "A` a@")
                && !ilike("%a`%", "A@ a@")
        );
    }
    #[test]
    fn a_literal_segment_at_an_end_is_compared_whole_in_either_mode() {
        assert!(
            like("tesela%", "tesela db")
                && !like("tesela%", "tesel")
                && !like("tesela%", "teselA db")
        );
        assert!(like("%é db", "café db") && !like("%é db", "cafe db") && !like("%tesela", "sela"));
        assert!(
            ilike("TESELA columna", "tesela COLUMNA")
                && !ilike("TESELA columna", "tesela columnas")
        );
        assert!(
            ilike("task%", "TA\u{17f}\u{212a} list")
                && ilike("%task", "a ta\u{17f}K")
                && !ilike("task%", "ta\u{17f}")
        );
        assert!(
            ilike("task%é", "TASK café")
                && ilike("é%task", "É tas\u{212a}")
                && !ilike("task", "tas")
        );
        assert!(
            ilike("ab", "AB")
                && !ilike("ab", "A")
                && !ilike("ab", "ABC")
                && ilike("a%b", "A\u{e9}B")
        );
    }
    #[test]
    fn a_text_of_a_length_the_pattern_cannot_have_is_not_compared() {
        let bytes = |pattern: &str, folded| LikePattern::new(pattern, folded).bytes;
        assert_eq!(bytes("añ_", false), (4, 7));
        assert_eq!(bytes("a%ñ_", false), (4, usize::MAX));
        assert_eq!(bytes("task", true), (4, 7));
        assert_eq!(bytes("té_", true), (4, 9));
        assert_eq!(bytes("", false), (0, 0));
        // The ends of what each pattern takes are still taken.
        assert!(
            like("añ_", "añb")
                && like("añ_", "añ🚀")
                && !like("añ_", "añ")
                && !like("añ_", "añ🚀x")
        );
        assert!(
            ilike("task", "TASK")
                && ilike("task", "ta\u{17f}\u{212a}")
                && !ilike("task", "tas")
                && !ilike("task", "taskk")
        );
        assert!(ilike("té_", "TÉ🚀") && ilike("é", "É") && like("", "") && !like("", " "));
    }

    #[test]
    fn every_character_that_folds_to_a_letter_is_within_the_bytes_of_that_letter() {
        for letter in every_character().filter(|letter| !matches!(letter, '%' | '_' | '\\')) {
            let folded = fold(letter);
            let (fewest, most) = LikePattern::new(&folded.to_string(), true).bytes;
            assert!((fewest..=most).contains(&letter.len_utf8()), "{letter:?} folds to {folded:?}");
        }
    }
}
