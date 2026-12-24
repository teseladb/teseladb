//! From a word to its normal forms. Translated from tsearch/spell.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlResult};

use super::build::byte_at;
use super::{
    Affix, AffixData, AffixTree, COMPOUND_BEGIN, COMPOUND_FORBID, COMPOUND_LAST, COMPOUND_MASK,
    COMPOUND_MIDDLE, COMPOUND_ONLY, CROSS_PRODUCT, Ispell, Mask, NONE, SpellData, matches,
};
use crate::fts::dict::Lexeme;

/// The most forms of a word, with the mark of their end.
const MAX_FORMS: usize = 1024;
/// The longest word, in bytes.
const MAX_LENGTH: usize = 256;

type Form = Vec<u8>;

/// Where the search of the affixes of a word is: before those that add nothing, or at a node.
#[derive(Clone, Copy)]
enum At {
    Start,
    Node(usize),
}

impl AffixTree {
    /// The affixes of the next length that a word has.
    fn next(&self, at: At, word: &[u8], level: &mut usize, suffix: bool) -> Option<&AffixData> {
        let mut node = match at {
            At::Start if !self.empty.affixes.is_empty() => return Some(&self.empty),
            At::Start => self.empty.node,
            At::Node(node) => node,
        };
        while node != NONE && *level < word.len() {
            let byte = byte_at(word, suffix, *level);
            let data = &self.nodes[node];
            let found = &data[data.binary_search_by_key(&byte, |d| d.byte).ok()?];
            *level += 1;
            if !found.affixes.is_empty() {
                return Some(found);
            }
            node = found.node;
        }
        None
    }
}

/// Undoes an affix, or gives `None` if the word cannot have it. `base` is how much of the word its suffix left, for the
/// prefixes that are looked at next.
fn undo(
    s: &mut Session,
    word: &[u8],
    affix: &Affix,
    context: u8,
    base: Option<usize>,
) -> SqlResult<Option<Form>> {
    let has = |flag| affix.flags & flag != 0;
    let refused = if context == 0 {
        has(COMPOUND_ONLY)
    } else if context & COMPOUND_BEGIN != 0 {
        has(COMPOUND_FORBID) || (!has(COMPOUND_BEGIN) && affix.suffix)
    } else if context & COMPOUND_MIDDLE != 0 {
        !has(COMPOUND_MIDDLE) || has(COMPOUND_FORBID)
    } else if context & COMPOUND_LAST != 0 {
        has(COMPOUND_FORBID) || (!has(COMPOUND_LAST) && !affix.suffix)
    } else {
        false
    };
    let (add, strip) = (affix.add.as_bytes(), affix.strip.as_bytes());
    if refused || word.len() < add.len() {
        return Ok(None);
    }
    let kept = word.len() - add.len();
    if kept + strip.len() >= 2 * MAX_LENGTH {
        return Ok(None);
    }
    let new = if affix.suffix {
        [&word[..kept], strip].concat()
    } else {
        // The word is only a prefix and a suffix.
        if base.is_some_and(|base| base + strip.len() <= add.len()) {
            return Ok(None);
        }
        [strip, &word[add.len()..]].concat()
    };
    let fits = match &affix.mask {
        Mask::Any => true,
        Mask::Regis(regis) => regis.matches(&new),
        Mask::Regex(pattern) => matches(s, &new, pattern)?,
    };
    Ok(fits.then_some(new))
}

fn add(forms: &mut Vec<Form>, form: Form) {
    if forms.len() < MAX_FORMS - 1 && forms.last() != Some(&form) {
        forms.push(form);
    }
}

fn find(node: &[SpellData], byte: u8) -> Option<&SpellData> {
    node.binary_search_by_key(&byte, |d| d.byte).ok().map(|at| &node[at])
}

/// One of the ways to cut a word.
#[derive(Clone, Default)]
struct Split(Vec<Form>);

impl Ispell {
    /// Whether a word is in the dictionary with a flag.
    fn has_word(&self, word: &[u8], flag: &str, context: u8) -> SqlResult<bool> {
        let context = context & COMPOUND_MASK;
        let mut node = self.root;
        for (at, byte) in word.iter().enumerate() {
            if node == NONE {
                return Ok(false);
            }
            let Some(data) = find(&self.words[node], *byte) else { return Ok(false) };
            if at + 1 == word.len() && data.word {
                if context == 0 {
                    if data.compound & COMPOUND_ONLY != 0 {
                        return Ok(false);
                    }
                } else if context & data.compound == 0 {
                    return Ok(false);
                }
                return self.has_flag(data.affix, flag);
            }
            node = data.node;
        }
        Ok(false)
    }

    /// Adds the forms of a word without each of its prefixes. `suffix` is the rule that made the word and how much it left.
    fn without_prefixes(
        &self,
        s: &mut Session,
        word: &[u8],
        context: u8,
        suffix: Option<(&Affix, usize)>,
        forms: &mut Vec<Form>,
    ) -> SqlResult<()> {
        let Some(prefixes) = &self.prefixes else { return Ok(()) };
        let (mut at, mut level) = (At::Start, 0);
        while let Some(found) = prefixes.next(at, word, &mut level, false) {
            for affix in found.affixes.iter().map(|a| &self.affixes[*a]) {
                let base = suffix.map(|(_, base)| base);
                let Some(new) = undo(s, word, affix, context, base)? else { continue };
                let crossed =
                    suffix.is_some_and(|(o, _)| affix.flags & o.flags & CROSS_PRODUCT != 0);
                let flag = if crossed { "" } else { &affix.flag };
                if self.has_word(&new, flag, context)? {
                    add(forms, new);
                }
            }
            at = At::Node(found.node);
        }
        Ok(())
    }

    /// The normal forms of a word that is not cut.
    fn forms(&self, s: &mut Session, word: &[u8], context: u8) -> SqlResult<Vec<Form>> {
        let mut forms = Vec::new();
        if word.len() > MAX_LENGTH {
            return Ok(forms);
        }
        if self.has_word(word, "", context)? {
            forms.push(word.to_vec());
        }
        self.without_prefixes(s, word, context, None, &mut forms)?;
        let Some(suffixes) = &self.suffixes else { return Ok(forms) };
        let (mut at, mut level) = (At::Start, 0);
        while let Some(found) = suffixes.next(at, word, &mut level, true) {
            for affix in found.affixes.iter().map(|a| &self.affixes[*a]) {
                let Some(new) = undo(s, word, affix, context, None)? else { continue };
                if self.has_word(&new, &affix.flag, context)? {
                    add(&mut forms, new.clone());
                }
                let base = word.len() - affix.add.len();
                self.without_prefixes(s, &new, context, Some((affix, base)), &mut forms)?;
            }
            at = At::Node(found.node);
        }
        Ok(forms)
    }

    /// The next affix of the compound words that is in a text, and where the text is cut. `here` asks for it at the start.
    fn cut(&self, next: &mut usize, text: &[u8], here: bool) -> Option<usize> {
        while let Some(affix) = self.compound_affixes.get(*next) {
            *next += 1;
            let bytes = affix.text.as_bytes();
            if text.len() <= bytes.len() {
                continue;
            }
            let found = if here {
                text.starts_with(bytes).then_some(0)
            } else {
                text.windows(bytes.len()).position(|w| w == bytes)
            };
            if let Some(at) = found {
                return Some(if affix.suffix { at + bytes.len() } else { 0 });
            }
        }
        None
    }

    /// The ways to cut a word from `start`. A search that goes on has the node it was at and the byte it was at, `least`.
    fn splits(
        &self,
        s: &mut Session,
        from: Option<usize>,
        before: &Split,
        word: &[u8],
        mut start: usize,
        least: Option<usize>,
    ) -> SqlResult<Vec<Split>> {
        s.check_stack()?;
        s.check()?;
        let mut node = from.unwrap_or(self.root);
        let mut level = if from.is_some() { least.unwrap_or(0) } else { start };
        let mut tried = vec![false; word.len()];
        let mut split = before.clone();
        let mut others = Vec::new();
        let over = |level: usize| least.is_none_or(|least| level > least);
        while level < word.len() {
            let mut next = 0;
            while level > start
                && let Some(cut) = self.cut(&mut next, &word[level..], node != NONE)
            {
                let length = level - start + cut;
                let end = start + length;
                if tried[end - 1] || !over(level + length - 1) || length >= MAX_LENGTH {
                    continue;
                }
                let context = if level == word.len() - 1 { COMPOUND_LAST } else { COMPOUND_MIDDLE };
                let forms = self.forms(s, &word[start..end], context)?;
                if !forms.is_empty() {
                    let mut new = split.clone();
                    tried[end - 1] = true;
                    new.0.extend(forms);
                    others.extend(self.splits(s, None, &new, word, end, Some(end))?);
                }
            }
            if node == NONE {
                break;
            }
            let Some(data) = find(&self.words[node], word[level]) else {
                node = NONE;
                level += 1;
                continue;
            };
            let context = if start == 0 {
                COMPOUND_BEGIN
            } else if level == word.len() - 1 {
                COMPOUND_LAST
            } else {
                COMPOUND_MIDDLE
            };
            let whole = data.word && data.compound & context != 0 && !tried[level];
            if whole && over(level) {
                if word.len() == level + 1 {
                    break;
                }
                // A longer word may start at the same place.
                others.extend(self.splits(s, Some(node), &split, word, start, Some(level))?);
                level += 1;
                split.0.push(word[start..level].to_vec());
                node = self.root;
                start = level;
                continue;
            }
            node = data.node;
            level += 1;
        }
        split.0.push(word[start..].to_vec());
        others.insert(0, split);
        Ok(others)
    }

    /// The lexemes of a word; none if it is not in the dictionary.
    pub fn normalize(&self, s: &mut Session, word: &[u8]) -> SqlResult<Vec<Lexeme>> {
        let mut lexemes = Vec::new();
        let mut put = |form: &Form, variant: u16| {
            if lexemes.len() < MAX_FORMS - 1 {
                let text = String::from_utf8_lossy(form);
                lexemes.push(Lexeme { variant, ..Lexeme::new(text) });
            }
        };
        let mut variant = 1u16;
        for form in self.forms(s, word, 0)? {
            put(&form, variant);
            variant = variant.wrapping_add(1);
        }
        if self.uses_compounds {
            for Split(stems) in self.splits(s, None, &Split::default(), word, 0, None)? {
                let Some((last, first)) = stems.split_last().filter(|(_, f)| !f.is_empty()) else {
                    continue;
                };
                for form in self.forms(s, last, COMPOUND_LAST)? {
                    first.iter().for_each(|stem| put(stem, variant));
                    put(&form, variant);
                    variant = variant.wrapping_add(1);
                }
            }
        }
        Ok(lexemes)
    }
}
