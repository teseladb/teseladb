//! The inline snapshots of this crate's tests.
//!
//! The tests brought with the code compare what a value shows with a text written next to the assertion, after
//! an `@`. The text is indented as the code around it is, and starts on the line after its quote. This gives
//! those tests their assertion: the text loses its first line when that is empty and the indentation all its
//! lines share, and both sides lose the line ends before them and the white space after them.

/// A value as it is compared: without line ends before it or white space after it.
pub fn shown(value: &str) -> String {
    value.replace("\r\n", "\n").trim_start_matches('\n').trim_end().to_string()
}

/// The text of a snapshot as it is compared.
pub fn expected(literal: &str) -> String {
    let literal = literal.replace("\r\n", "\n");
    let mut lines: Vec<&str> = literal.trim_end().split('\n').collect();
    if lines.len() > 1 && lines[0].is_empty() {
        lines.remove(0);
    }
    // A text of one line is as it was written; one of several loses what all of them are indented by.
    let indentation = if lines.len() > 1 {
        lines
            .iter()
            .filter(|line| !line.is_empty())
            .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
            .min()
            .unwrap_or(0)
    } else {
        0
    };
    let lines: Vec<&str> = lines.iter().map(|line| line.get(indentation..).unwrap_or("")).collect();
    shown(&lines.join("\n"))
}

/// Asserts that a value shows the text written after the `@`.
#[macro_export]
macro_rules! assert_snapshot {
    ($value:expr, @$literal:literal $(,)?) => {{
        let shown = $crate::snapshot::shown(&$value.to_string());
        let expected = $crate::snapshot::expected($literal);
        assert_eq!(
            shown, expected,
            "the value is not its snapshot:\n{shown}\n--- its snapshot:\n{expected}"
        );
    }};
}

pub use crate::assert_snapshot;

/// Asserts that a value, shown the way a debugger shows it with each part on its line, is the text written after
/// the `@`.
#[macro_export]
macro_rules! assert_debug_snapshot {
    ($value:expr, @$literal:literal $(,)?) => {{
        let shown = $crate::snapshot::shown(&format!("{:#?}", $value));
        let expected = $crate::snapshot::expected($literal);
        assert_eq!(
            shown, expected,
            "the value is not its snapshot:\n{shown}\n--- its snapshot:\n{expected}"
        );
    }};
}

pub use crate::assert_debug_snapshot;

#[cfg(test)]
mod tests {
    use super::{expected, shown};

    #[test]
    fn a_snapshot_of_one_line_is_as_it_was_written() {
        assert_eq!(expected("  two words "), "  two words");
        assert_eq!(expected(""), "");
    }

    #[test]
    fn a_snapshot_of_several_lines_loses_its_first_empty_line_and_the_shared_indentation() {
        let literal = "\n        +---+\n        | a |\n          x\n\n        +---+\n        ";
        assert_eq!(expected(literal), "+---+\n| a |\n  x\n\n+---+");
        assert_eq!(expected("first\n  second\n"), "first\n  second");
        assert_eq!(expected("\n\ta\r\n\t\tb"), "a\n\tb");
    }

    #[test]
    fn a_value_keeps_its_own_indentation() {
        assert_eq!(shown("\n\n  a\n  b  \n\n"), "  a\n  b");
    }

    #[test]
    fn a_value_is_compared_with_the_text_after_the_at() {
        assert_snapshot!(format!("{}\n{}", "+--+", "|ab|"), @"
        +--+
        |ab|
        ");
        assert_snapshot!(7, @"7");
    }

    #[test]
    #[should_panic(expected = "the value is not its snapshot")]
    fn a_value_that_shows_another_text_fails() {
        assert_snapshot!("  indented", @"indented");
    }

    #[test]
    fn a_value_shown_as_a_debugger_shows_it_is_compared_with_its_snapshot() {
        crate::assert_debug_snapshot!(vec!["pre", "post"], @r#"
        [
            "pre",
            "post",
        ]
        "#);
        crate::assert_debug_snapshot!(Some(3), @"
        Some(
            3,
        )
        ");
    }
}
