//! The `?` placeholders of the JDBC drivers as the node's `$1`, `$2`… (025 FR-076): a driver for BI tools prepares
//! `SELECT … WHERE a = ?` and binds the values by position, and the node's SQL numbers its parameters.
//!
//! Only the text outside quotes and comments changes: `'?'`, `"a?"`, `-- ?` and `/* ? */` stay. A statement that
//! already numbers its parameters (`$1`) is left as it is, so that `?` keeps its meaning of operator there, and `??`
//! is the escape of an operator `?` in a statement with placeholders, as the JDBC drivers write it.

use std::borrow::Cow;

/// The byte ranges of `text` outside its quotes (`'…'`, `"…"`) and comments (`-- …`, `/* … */`).
fn code_ranges(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut ranges = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        let skip_to = match b[i] {
            q @ (b'\'' | b'"') => {
                let close = b[i + 1..].iter().position(|c| *c == q).map_or(b.len(), |p| i + 2 + p);
                Some(close)
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                Some(b[i..].iter().position(|c| *c == b'\n').map_or(b.len(), |p| i + p))
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                Some(text[i + 2..].find("*/").map_or(b.len(), |p| i + 2 + p + 2))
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
    ranges
}

/// `text` with each `?` outside quotes and comments as `$1`, `$2`… in order and each `??` as an operator `?`; the
/// same text when it numbers its parameters already or has no `?`.
#[must_use]
pub fn numbered(text: &str) -> Cow<'_, str> {
    let ranges = code_ranges(text);
    let b = text.as_bytes();
    let numbers_already = ranges
        .iter()
        .any(|&(s, e)| b[s..e].windows(2).any(|w| w[0] == b'$' && w[1].is_ascii_digit()));
    let questions = ranges.iter().any(|&(s, e)| b[s..e].contains(&b'?'));
    if numbers_already || !questions {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut number = 0usize;
    let mut copied = 0;
    for &(start, end) in &ranges {
        out.push_str(&text[copied..start]);
        let mut i = start;
        while i < end {
            if b[i] == b'?' {
                if b.get(i + 1) == Some(&b'?') && i + 1 < end {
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
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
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
    fn quotes_and_comments_that_do_not_end_hold_the_rest() {
        assert_eq!(numbered("SELECT ? , 'open ?"), "SELECT $1 , 'open ?");
        assert_eq!(numbered("SELECT ? /* open ?"), "SELECT $1 /* open ?");
        assert_eq!(numbered("SELECT ñ, ? -- ?"), "SELECT ñ, $1 -- ?");
    }
}
