//! The split of a text into words before the BPE merges (026 T310, FR-020): the expression
//! [`SPLIT_LETTERS_DIGITS_PUNCTUATION`] run as a backtracking engine runs it, written out by hand.
//!
//! The expression is seven alternatives tried in order at each place, the first that matches giving the word:
//!
//! 1. an optional character that is not a line break, a letter or a digit, upper-case letters and marks (`Lu Lt Lm Lo
//!    M`) as many as the rest allows, then at least one lower-case letter or mark (`Ll Lm Lo M`), then an optional
//!    English contraction (`'s 't 're 've 'm 'll 'd`, in any case);
//! 2. the same with at least one upper-case letter and any number of lower-case ones;
//! 3. one to three digits (`N`);
//! 4. an optional space, at least one character that is not white space, a letter or a digit, then any line breaks
//!    and slashes;
//! 5. white space ending in line breaks: the longest run of white space that ends in a line break;
//! 6. white space not followed by a character that is not white space: the run less its last character when a
//!    character follows it, the whole run at the end of the text;
//! 7. any run of white space.
//!
//! Each quantifier is greedy and gives back one character at a time, so the first match is the one written for each
//! alternative below. Every character starts a match of one of them (a mark matches the first), and a character none
//! matches would be a word of its own, as the original keeps the text between matches. White space is Unicode's
//! `White_Space`, the classes are the general categories of the crate's tables.
//!
//! [`SPLIT_LETTERS_DIGITS_PUNCTUATION`]: crate::executor::SPLIT_LETTERS_DIGITS_PUNCTUATION

use super::tables::{
    CLASS_WHITE_SPACE, GC_LL, GC_LM, GC_LO, GC_LT, GC_LU, GC_MC, GC_ME, GC_MN, GC_ND, GC_NL, GC_NO,
};
use super::unicode::{class, general_category};

/// The contractions of the expression, in its order, lower-case.
const CONTRACTIONS: [&str; 7] = ["s", "t", "re", "ve", "m", "ll", "d"];
/// The long s, which folds to `s` when the case is ignored.
const LONG_S: char = '\u{17F}';

fn is_letter(c: char) -> bool {
    matches!(general_category(c), GC_LU | GC_LL | GC_LT | GC_LM | GC_LO)
}

fn is_digit(c: char) -> bool {
    matches!(general_category(c), GC_ND | GC_NL | GC_NO)
}

fn is_mark(c: char) -> bool {
    matches!(general_category(c), GC_MN | GC_MC | GC_ME)
}

fn is_space(c: char) -> bool {
    class(c) & CLASS_WHITE_SPACE != 0
}

fn is_line_break(c: char) -> bool {
    c == '\r' || c == '\n'
}

/// `[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]`.
fn is_upper(c: char) -> bool {
    matches!(general_category(c), GC_LU | GC_LT | GC_LM | GC_LO) || is_mark(c)
}

/// `[\p{Ll}\p{Lm}\p{Lo}\p{M}]`.
fn is_lower(c: char) -> bool {
    matches!(general_category(c), GC_LL | GC_LM | GC_LO) || is_mark(c)
}

/// `[^\r\n\p{L}\p{N}]`.
fn is_lead(c: char) -> bool {
    !is_line_break(c) && !is_letter(c) && !is_digit(c)
}

/// `[^\s\p{L}\p{N}]`.
fn is_symbol(c: char) -> bool {
    !is_space(c) && !is_letter(c) && !is_digit(c)
}

/// Characters from `at` on that satisfy `f`.
fn run(cs: &[char], at: usize, f: impl Fn(char) -> bool) -> usize {
    cs.get(at..).map_or(0, |rest| rest.iter().take_while(|&&c| f(c)).count())
}

/// Whether `c` is `want`, an ASCII lower-case letter, when the case is ignored.
fn folds_to(c: char, want: char) -> bool {
    c.to_ascii_lowercase() == want || (want == 's' && c == LONG_S)
}

/// The length of the contraction at `at`, 0 without one.
fn contraction(cs: &[char], at: usize) -> usize {
    if cs.get(at) != Some(&'\'') {
        return 0;
    }
    for word in CONTRACTIONS {
        let fits = word
            .chars()
            .enumerate()
            .all(|(k, w)| cs.get(at + 1 + k).is_some_and(|&c| folds_to(c, w)));
        if fits {
            return 1 + word.len();
        }
    }
    0
}

/// The leads to try at `at`: the optional character taken first, then left out.
fn leads(cs: &[char], at: usize) -> impl Iterator<Item = usize> {
    let taken = cs.get(at).is_some_and(|&c| is_lead(c));
    [taken.then_some(at + 1), Some(at)].into_iter().flatten()
}

/// Alternative 1.
fn lower_word(cs: &[char], at: usize) -> Option<usize> {
    for q in leads(cs, at) {
        let upper = run(cs, q, is_upper);
        for j in (0..=upper).rev() {
            let lower = run(cs, q + j, is_lower);
            if lower > 0 {
                let end = q + j + lower;
                return Some(end + contraction(cs, end));
            }
        }
    }
    None
}

/// Alternative 2.
fn upper_word(cs: &[char], at: usize) -> Option<usize> {
    for q in leads(cs, at) {
        let upper = run(cs, q, is_upper);
        if upper > 0 {
            let end = q + upper;
            let end = end + run(cs, end, is_lower);
            return Some(end + contraction(cs, end));
        }
    }
    None
}

/// Alternatives 3 to 7.
fn other_word(cs: &[char], at: usize) -> Option<usize> {
    let digits = run(cs, at, is_digit);
    if digits > 0 {
        return Some(at + digits.min(3));
    }
    let space_first = usize::from(cs.get(at) == Some(&' '));
    for q in [at + space_first, at] {
        let symbols = run(cs, q, is_symbol);
        if symbols > 0 {
            let end = q + symbols;
            return Some(end + run(cs, end, |c| is_line_break(c) || c == '/'));
        }
        if space_first == 0 {
            break;
        }
    }
    let spaces = run(cs, at, is_space);
    if spaces == 0 {
        return None;
    }
    for j in (0..=spaces).rev() {
        let breaks = run(cs, at + j, is_line_break);
        if breaks > 0 {
            return Some(at + j + breaks);
        }
    }
    if at + spaces == cs.len() {
        return Some(at + spaces);
    }
    if spaces >= 2 {
        return Some(at + spaces - 1);
    }
    Some(at + spaces)
}

/// The end of the word that starts at `at`, if one does.
fn word_at(cs: &[char], at: usize) -> Option<usize> {
    lower_word(cs, at).or_else(|| upper_word(cs, at)).or_else(|| other_word(cs, at))
}

/// Gives each word of `text` to `out`, in order: the words cover the text.
pub fn split_words<'t>(text: &'t str, cs: &mut Vec<char>, out: &mut impl FnMut(&'t str)) {
    cs.clear();
    cs.extend(text.chars());
    let mut offsets = text.char_indices().map(|(i, _)| i).chain([text.len()]);
    let mut byte_at = Vec::with_capacity(cs.len() + 1);
    byte_at.extend(&mut offsets);
    let mut at = 0;
    let mut gap = None;
    while at < cs.len() {
        match word_at(cs, at) {
            Some(end) => {
                if let Some(start) = gap.take() {
                    out(&text[byte_at[start]..byte_at[at]]);
                }
                out(&text[byte_at[at]..byte_at[end]]);
                at = end;
            }
            None => {
                gap.get_or_insert(at);
                at += 1;
            }
        }
    }
    if let Some(start) = gap {
        out(&text[byte_at[start]..]);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
