//! The text of a statement without its values, for the log and the audit of a node (013 FR-027, 025 FR-078).

use super::{Scanner, keywords, kind};

/// What a literal is written as.
pub const HIDDEN: &str = "?";

/// A text with [`HIDDEN`] in the place of each number and string: its names, words, operators and parameters stay, so that
/// the statement can still be told. A comment can have anything, so it goes. A text that does not read is hidden whole.
#[must_use]
pub fn without_values(text: &str) -> String {
    let mut scanner = Scanner::new(text, keywords());
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    loop {
        let Ok(token) = scanner.next_alone() else { return HIDDEN.to_owned() };
        let between = text.get(last..token.start).unwrap_or_default();
        out.push_str(if between.trim().is_empty() { between } else { " " });
        match token.kind {
            0 => return out,
            kind::ICONST
            | kind::FCONST
            | kind::SCONST
            | kind::USCONST
            | kind::BCONST
            | kind::XCONST => out.push_str(HIDDEN),
            _ => out.push_str(text.get(token.start..token.end).unwrap_or_default()),
        }
        last = token.end;
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_values_of_a_statement_go_and_its_names_stay() {
        let cases = [
            (
                "SELECT \"Name\", 'secret' AS s FROM people WHERE age > 42.5 AND tag = $1 LIMIT 10",
                "SELECT \"Name\", ? AS s FROM people WHERE age > ? AND tag = $1 LIMIT ?",
            ),
            ("SELECT E'a\\nb', X'ff', B'01', U&'\\0061', 1.5e3, 0x1F", "SELECT ?, ?, ?, ?, ?, ?"),
            ("DO $body$ SELECT 'x' $body$", "DO ?"),
            ("ALTER ROLE ana PASSWORD 'it''s'", "ALTER ROLE ana PASSWORD ?"),
            ("SELECT a /* card 4111 */ FROM t -- pin 1234", "SELECT a FROM t "),
            ("SELECT 1\n  FROM t", "SELECT ?\n  FROM t"),
            ("SELECT 'one'\n 'two'", "SELECT ?"),
            ("", ""),
        ];
        for (text, shown) in cases {
            assert_eq!(without_values(text), shown);
        }
    }

    #[test]
    fn a_text_that_does_not_read_is_hidden_whole() {
        for text in ["SELECT 'unterminated", "SELECT a /* b", "SELECT 12ab", "SELECT \"\""] {
            assert_eq!(without_values(text), HIDDEN, "{text}");
        }
    }
}
