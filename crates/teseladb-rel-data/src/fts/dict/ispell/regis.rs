//! The small expressions most masks are: letters and sets of letters. Translated from tsearch/regis.c of the reference (see
//! NOTICE).

use teseladb_rel_types::collation::Locale;

use super::super::files::is_letter;

/// An expression: the letters in each place, or those that cannot be there.
#[derive(Debug)]
pub struct Regis {
    suffix: bool,
    nodes: Vec<(bool, String)>,
}

impl Regis {
    /// The expression of a text, or `None` if it has anything else.
    pub fn new(letters: &Locale, text: &str, suffix: bool) -> Option<Regis> {
        let mut nodes: Vec<(bool, String)> = Vec::new();
        // The set that is open, and whether it can end.
        let (mut open, mut full) = (false, false);
        for c in text.chars() {
            match (c, nodes.last_mut()) {
                ('[', _) if !open => {
                    nodes.push((true, String::new()));
                    (open, full) = (true, false);
                }
                ('^', Some(set)) if open && !full => {
                    set.0 = false;
                    full = true;
                }
                (']', _) if open && full => open = false,
                (c, Some(set)) if open && is_letter(letters, c) => {
                    set.1.push(c);
                    full = true;
                }
                (c, _) if !open && is_letter(letters, c) => nodes.push((true, c.into())),
                _ => return None,
            }
        }
        (!open).then_some(Regis { suffix, nodes })
    }

    /// Whether the start or the end of a word is like this.
    pub fn matches(&self, word: &[u8]) -> bool {
        let word = String::from_utf8_lossy(word);
        let len = word.chars().count();
        let Some(over) = len.checked_sub(self.nodes.len()) else { return false };
        let chars = word.chars().skip(if self.suffix { over } else { 0 });
        self.nodes.iter().zip(chars).all(|((of, set), c)| set.contains(c) == *of)
    }
}

#[cfg(test)]
mod tests {
    use super::Regis;
    use teseladb_rel_types::collation::Locale;

    #[test]
    fn it_reads_letters_and_sets_only() {
        for good in ["", "a", "[ab]c", "[^ab]", "ab[^c]d", "[^]"] {
            assert!(Regis::new(&Locale::C, good, true).is_some(), "{good}");
        }
        for bad in [".", "a.", "[a", "[]", "[a-b]", "a]", "[a^]", "1"] {
            assert!(Regis::new(&Locale::C, bad, true).is_none(), "{bad}");
        }
    }

    #[test]
    fn it_looks_at_one_end_of_the_word() {
        let of = |text, suffix| Regis::new(&Locale::C, text, suffix).unwrap();
        assert!(of("[^aeiou]y", true).matches(b"sky"));
        assert!(!of("[^aeiou]y", true).matches(b"key"));
        assert!(!of("[^aeiou]y", true).matches(b"y"));
        assert!(of("s[kt]", false).matches(b"sty"));
        assert!(!of("s[kt]", false).matches(b"asty"));
    }
}
