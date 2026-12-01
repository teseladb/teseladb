//! The `?` placeholders of the JDBC drivers as the node's `$1`, `$2`… (025 FR-076): a driver for BI tools prepares
//! `SELECT … WHERE a = ?` and binds the values by position, and the node's SQL numbers its parameters.
//!
//! Only the text outside quotes and comments changes, as the node's SQL reads them: `'?'`, `E'\'?'`, `$$ ? $$`,
//! `$tag$ ? $tag$`, `"a?"`, `` `a?` ``, `-- ?` and `/* /* ? */ ? */` (comments nest) stay. A statement that already
//! numbers its parameters (`$1`, not the `$1` inside a name such as `a$1`) is left as it is, so that `?` keeps its
//! meaning of operator there, and `??` is the escape of an operator `?` in a statement with placeholders, as the
//! JDBC drivers write it.

use std::borrow::Cow;

/// The code of a statement: the byte ranges outside its quotes and comments, and whether it numbers parameters.
struct Code {
    /// The byte ranges outside quotes and comments, in order.
    ranges: Vec<(usize, usize)>,
    /// Whether a `$` and a digit outside quotes, comments and names number a parameter.
    numbered: bool,
}

/// Whether `c` continues an unquoted name, keyword or number (`$` and digits included, and every byte of a
/// character beyond ASCII), as the node's SQL reads them.
fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'#' | b'@') || c >= 0x80
}

/// The end of the text quoted by `quote` whose content starts at `from`: a doubled quote is the quote itself and,
/// when `backslash`, a backslash escapes the byte after it (`E'…'`). The end of `b` when it does not close.
fn quoted_end(b: &[u8], from: usize, quote: u8, backslash: bool) -> usize {
    let mut i = from;
    while i < b.len() {
        match b[i] {
            b'\\' if backslash => i += 2,
            c if c == quote && b.get(i + 1) == Some(&quote) => i += 2,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// The end of the comment whose content starts at `from` (after `/*`): comments nest. The end of `b` when it does
/// not close.
fn comment_end(b: &[u8], from: usize) -> usize {
    let (mut depth, mut i) = (1usize, from);
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                i += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    b.len()
}

/// The end of the dollar-quoted text that opens at `i` (`$$…$$`, `$tag$…$tag$`), when one opens there; the end of
/// `text` when it does not close. A tag does not start with a digit: `$1` is a parameter.
fn dollar_quote_end(text: &str, i: usize) -> Option<usize> {
    let b = text.as_bytes();
    let tag =
        b[i + 1..].iter().position(|c| !(c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80))?;
    if b.get(i + 1 + tag) != Some(&b'$') || (tag > 0 && b[i + 1].is_ascii_digit()) {
        return None;
    }
    // `$` is one byte, so both cuts are at characters' edges.
    let delimiter = &text[i..i + 2 + tag];
    let body = i + 2 + tag;
    Some(text[body..].find(delimiter).map_or(b.len(), |p| body + p + delimiter.len()))
}

/// The code of `text`.
fn code_of(text: &str) -> Code {
    let b = text.as_bytes();
    let mut ranges = Vec::new();
    let mut numbered = false;
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        let skip_to = match b[i] {
            b'\'' => Some(quoted_end(b, i + 1, b'\'', false)),
            q @ (b'"' | b'`') => Some(quoted_end(b, i + 1, q, false)),
            // An escape string; a name is skipped whole below, so this `E` starts a word.
            b'e' | b'E' if b.get(i + 1) == Some(&b'\'') => Some(quoted_end(b, i + 2, b'\'', true)),
            b'-' if b.get(i + 1) == Some(&b'-') => {
                Some(b[i..].iter().position(|c| *c == b'\n').map_or(b.len(), |p| i + p))
            }
            b'/' if b.get(i + 1) == Some(&b'*') => Some(comment_end(b, i + 2)),
            b'$' => {
                let end = dollar_quote_end(text, i);
                if end.is_none() && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    numbered = true;
                }
                end
            }
            c if is_word_byte(c) => {
                i += b[i..].iter().position(|c| !is_word_byte(*c)).unwrap_or(b.len() - i);
                continue;
            }
            _ => None,
        };
        match skip_to {
            Some(end) => {
                ranges.push((start, i));
                start = end;
                i = end;
            }
            None => i += 1,
        }
    }
    ranges.push((start, b.len().max(start)));
    Code { ranges, numbered }
}

/// `text` with each `?` outside quotes and comments as `$1`, `$2`… in order and each `??` as an operator `?`; the
/// same text when it numbers its parameters already or has no `?` that stands as a placeholder.
///
/// A `?` right after a name's character or a `$` (`a?`, `x$?`, `10?`) is not a token of its own, as the node's SQL
/// reads it: it belongs to that token or to an operator there, and it stays, with the `?` that follow it.
#[must_use]
pub fn numbered(text: &str) -> Cow<'_, str> {
    let Code { ranges, numbered: numbers_already } = code_of(text);
    let b = text.as_bytes();
    let questions = ranges.iter().any(|&(s, e)| b[s..e].contains(&b'?'));
    if numbers_already || !questions {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut number = 0usize;
    let mut changed = false;
    let mut copied = 0;
    for &(start, end) in &ranges {
        out.push_str(&text[copied..start]);
        let mut i = start;
        while i < end {
            if b[i] == b'?' && i > 0 && is_word_byte(b[i - 1]) {
                // Glued to the token before it: this `?` and those right after it stay.
                let run = b[i..end].iter().take_while(|c| **c == b'?').count();
                out.push_str(&text[i..i + run]);
                i += run;
                continue;
            }
            if b[i] == b'?' {
                changed = true;
                // A range ends at a quote, a comment, a dollar quote or the text's end, never at a `?`: a `?` after
                // this one is in the same range.
                if b.get(i + 1) == Some(&b'?') {
                    out.push('?');
                    i += 2;
                } else {
                    number += 1;
                    out.push('$');
                    out.push_str(&number.to_string());
                    i += 1;
                }
                continue;
            }
            // Copy up to the next `?` or the end of the range in one piece (`?` is one byte, so the cut is a char's).
            let next = b[i..end].iter().position(|c| *c == b'?').map_or(end, |p| i + p);
            out.push_str(&text[i..next]);
            i = next;
        }
        copied = end;
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_question_mark_outside_quotes_and_comments_is_numbered_in_order() {
        let text =
            "SELECT * FROM t WHERE a = ? AND b = '?' -- ?\n AND \"c?\" = ? /* ? */ AND d IN (?, ?)";
        assert_eq!(
            numbered(text),
            "SELECT * FROM t WHERE a = $1 AND b = '?' -- ?\n AND \"c?\" = $2 /* ? */ AND d IN ($3, $4)"
        );
    }

    #[test]
    fn a_statement_with_numbered_parameters_or_without_question_marks_stays_as_it_is() {
        let numbered_already = "SELECT * FROM t WHERE a = $1 AND j ? 'k'";
        assert!(matches!(numbered(numbered_already), Cow::Borrowed(_)));
        assert!(matches!(numbered("SELECT 'a?b'"), Cow::Borrowed(_)));
        assert!(matches!(numbered("SELECT 1"), Cow::Borrowed(_)));
    }

    #[test]
    fn a_doubled_question_mark_is_the_operator() {
        assert_eq!(
            numbered("SELECT * FROM t WHERE j ?? 'k' AND a = ?"),
            "SELECT * FROM t WHERE j ? 'k' AND a = $1"
        );
    }

    #[test]
    fn question_marks_inside_dollar_quotes_escape_strings_nested_comments_and_backticks_stay() {
        let text = "SELECT $$ ? $$, $tag$ ? $$ ? $tag$, E'it\\'s ?', `c?`, ? /* a /* ? */ ? */ FROM t WHERE a = ?";
        assert_eq!(
            numbered(text),
            "SELECT $$ ? $$, $tag$ ? $$ ? $tag$, E'it\\'s ?', `c?`, $1 /* a /* ? */ ? */ FROM t WHERE a = $2"
        );
    }

    #[test]
    fn a_dollar_and_digit_inside_a_name_or_a_quote_does_not_number_the_statement() {
        assert_eq!(numbered("SELECT a$1 FROM t WHERE b = ?"), "SELECT a$1 FROM t WHERE b = $1");
        assert_eq!(
            numbered("SELECT '$1', $q$ $2 $q$ WHERE b = ?"),
            "SELECT '$1', $q$ $2 $q$ WHERE b = $1"
        );
        // A doubled quote inside a quote, and a name ending in E before a quote, are not escape strings.
        assert_eq!(numbered("SELECT 'it''s ?', ?"), "SELECT 'it''s ?', $1");
        assert_eq!(numbered("SELECT name'\\', ?"), "SELECT name'\\', $1");
    }

    #[test]
    fn a_question_mark_glued_to_a_name_or_a_dollar_is_part_of_that_token() {
        // After a name's character or a `$`, the `?` is the token's or an operator's, never a placeholder.
        assert_eq!(numbered("SELECT a? FROM t WHERE b = ?"), "SELECT a? FROM t WHERE b = $1");
        assert_eq!(numbered("SELECT x$?, c??, 10?, ñ?, ?"), "SELECT x$?, c??, 10?, ñ?, $1");
        assert!(matches!(numbered("SELECT a?, b??"), Cow::Borrowed(_)));
        // After a quote, a bracket or a space it stands alone.
        assert_eq!(numbered("SELECT f(?), '?'?, (?)"), "SELECT f($1), '?'$2, ($3)");
    }

    #[test]
    fn quotes_and_comments_that_do_not_end_hold_the_rest() {
        assert_eq!(numbered("SELECT ? , 'open ?"), "SELECT $1 , 'open ?");
        assert_eq!(numbered("SELECT ? /* open ?"), "SELECT $1 /* open ?");
        assert_eq!(numbered("SELECT ñ, ? -- ?"), "SELECT ñ, $1 -- ?");
    }
}
