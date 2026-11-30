//! A quoted identifier takes only the quotes of the dialect (`'`, `"`, `` ` ``) and is written back with them.

use teseladb_sqlparse::ast::Ident;
use teseladb_sqlparse::tokenizer::Span;

#[test]
fn an_identifier_is_written_back_with_its_quote() {
    for (quote, written) in [('"', "\"a\"\"b\""), ('\'', "'a\"b'"), ('`', "`a\"b`")] {
        assert_eq!(Ident::with_quote(quote, "a\"b").to_string(), written);
        let spanned = Ident::with_quote_and_span(quote, Span::empty(), "a\"b");
        assert_eq!(spanned.to_string(), written);
        assert_eq!(spanned.quote_style, Some(quote));
    }
    assert_eq!(Ident::new("a").to_string(), "a");
}

#[test]
#[should_panic(expected = "quote ==")]
fn a_bracket_is_not_a_quote_of_the_dialect() {
    let _ = Ident::with_quote('[', "a");
}

#[test]
#[should_panic(expected = "quote ==")]
fn a_bracket_is_not_a_quote_of_the_dialect_with_a_span_either() {
    let _ = Ident::with_quote_and_span('[', Span::empty(), "a");
}
