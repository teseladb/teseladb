//! A LIKE pattern compared with a text: `%` is any run of characters, `_` is any one character, and a backslash
//! makes the character after it stand for itself.
//!
//! The pattern is cut at its `%` into segments of characters and `_`. The first segment must be the start of the
//! text and the last its end; each one between them is looked for from where the one before ended, and the first
//! place it is found at is as good as any later one. Without regard to case, two letters are the same when they
//! fold to the same letter.

/// What a place of a segment takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// This character, folded when the pattern is without regard to case.
    Char(char),
    /// Any one character.
    Any,
}

/// A LIKE pattern made ready to be compared with many texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LikePattern {
    /// What is between the `%` of the pattern: one segment more than it has `%`.
    segments: Vec<Vec<Unit>>,
    folded: bool,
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
        let mut segments = vec![Vec::new()];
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
        Self { segments, folded }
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
        let (first, rest) = self.segments.split_first().expect("there is always a segment");
        let Some(mut at) = self.ends_from(first, text, 0) else { return false };
        let Some((last, between)) = rest.split_last() else {
            // No `%`: the one segment is the whole text.
            return at == text.len();
        };
        let Some(tail) = self.starts_at_the_end(last, text) else { return false };
        // The segments between must fit before the last one starts.
        let body = &text[..tail.max(at)];
        for segment in between {
            let found = body[at..]
                .char_indices()
                .map(|(offset, _)| at + offset)
                .chain(std::iter::once(body.len()))
                .find_map(|start| self.ends_from(segment, body, start));
            match found {
                Some(end) => at = end,
                None => return false,
            }
        }
        at <= tail
    }
}

#[cfg(test)]
mod tests {
    use super::{LikePattern, fold};

    fn like(pattern: &str, text: &str) -> bool {
        LikePattern::new(pattern, false).is_match(text)
    }

    fn ilike(pattern: &str, text: &str) -> bool {
        LikePattern::new(pattern, true).is_match(text)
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
}
