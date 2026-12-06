//! The split before the merges, word by word as the expression gives them.

use super::*;

fn words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    split_words(text, &mut Vec::new(), &mut |w| out.push(w));
    out
}

#[test]
fn letters_take_the_space_before_them_and_a_contraction_after() {
    assert_eq!(
        words("Hello world's  test\n\n123456 ,.!?"),
        ["Hello", " world's", " ", " test", "\n\n", "123", "456", " ,.!?"]
    );
}

#[test]
fn upper_case_words_and_contractions_in_any_case() {
    assert_eq!(words("DON'T stop"), ["DON'T", " stop"]);
    assert_eq!(words("it\u{17F}'\u{17F}"), ["it\u{17F}'\u{17F}"]);
    assert_eq!(words("CamelCase"), ["Camel", "Case"]);
}

#[test]
fn white_space_at_the_end_is_one_word_and_before_a_word_leaves_one_space() {
    assert_eq!(words("a  "), ["a", "  "]);
    assert_eq!(words("a \t b"), ["a", " \t", " b"]);
    assert_eq!(words("x \n y"), ["x", " \n", " y"]);
}

#[test]
fn marks_and_ideographs_are_letters_of_a_word() {
    assert_eq!(words("e\u{301}t\u{e9} 漢字。"), ["e\u{301}t\u{e9}", " 漢字", "。"]);
    assert_eq!(words("\u{301}"), ["\u{301}"]);
}

#[test]
fn the_words_cover_the_text() {
    let text = "a1b2 -- ¿Qué?\r\n\u{a0}x/y\n/";
    assert_eq!(words(text).concat(), text);
}
