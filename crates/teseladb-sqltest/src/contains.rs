//! Assertions over texts: whether an error message, a plan drawn as text or a value shown holds a piece of text.
//!
//! They are macros so that a failure points at the line of the test. Both arguments are anything that converts into
//! a `String`.

/// Fails unless the first text holds the second, showing both.
///
/// ```
/// teseladb_sqltest::assert_contains!("Error during planning: no field a", "no field");
/// ```
#[macro_export]
macro_rules! assert_contains {
    ($actual:expr, $expected:expr) => {{
        let actual: String = $actual.into();
        let expected: String = $expected.into();
        assert!(
            actual.contains(&expected),
            "the text does not hold what was expected.\n\nexpected:\n{expected}\n\nactual:\n{actual}"
        );
    }};
}

/// Fails if the first text holds the second, showing both.
///
/// ```
/// teseladb_sqltest::assert_not_contains!("Projection: a", "Filter");
/// ```
#[macro_export]
macro_rules! assert_not_contains {
    ($actual:expr, $unexpected:expr) => {{
        let actual: String = $actual.into();
        let unexpected: String = $unexpected.into();
        assert!(
            !actual.contains(&unexpected),
            "the text holds what it should not.\n\nunexpected:\n{unexpected}\n\nactual:\n{actual}"
        );
    }};
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_text_that_holds_the_piece_passes() {
        crate::assert_contains!("Schema error: No field named a", String::from("No field"));
        crate::assert_not_contains!("Projection: a", "Filter");
    }

    #[test]
    #[should_panic(expected = "does not hold what was expected")]
    fn a_text_without_the_piece_fails_with_both_shown() {
        crate::assert_contains!("Projection: a", "Filter");
    }

    #[test]
    #[should_panic(expected = "holds what it should not")]
    fn a_text_with_an_unwanted_piece_fails() {
        crate::assert_not_contains!("Filter: a > 1", "Filter");
    }
}
