//! Cases of the scanner, from strings.sql, numerology.sql and unicode.sql of the reference and their results.

use teseladb_rel_testkit::Kit;

use super::*;

fn tokens(text: &str) -> SqlResult<Vec<Token>> {
    let kit = Kit::new(&[]);
    let mut filter = Filter::new(text, None);
    let mut out = Vec::new();
    loop {
        let token = filter.next(&kit.session)?;
        if token.kind == 0 {
            return Ok(out);
        }
        out.push(token);
    }
}

fn values(text: &str) -> Vec<(u16, Lexeme)> {
    tokens(text).unwrap().into_iter().map(|t| (t.kind, t.value)).collect()
}

fn text(text: &str) -> Lexeme {
    Lexeme::Str(text.to_owned())
}

fn failure(text: &str) -> String {
    tokens(text).unwrap_err().message
}

#[test]
fn the_words_are_in_order_and_are_found_in_any_case() {
    assert!(keywords().windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(
        keyword(keywords(), "SeLeCt").map(|k| (k.1, k.2)),
        Some((kind::SELECT, Category::Reserved))
    );
    assert_eq!(keyword(keywords(), "selec"), None);
    assert_eq!(
        values("Abc \"Abc\" \"a\"\"b\""),
        [(kind::IDENT, text("abc")), (kind::IDENT, text("Abc")), (kind::IDENT, text("a\"b"))]
    );
}

#[test]
fn the_numbers_keep_their_form() {
    assert_eq!(
        values("0b10_01 0o17 0xFF 1_000 2147483648 1.5e-3 .5 1. $7"),
        [
            (kind::ICONST, Lexeme::Int(9)),
            (kind::ICONST, Lexeme::Int(15)),
            (kind::ICONST, Lexeme::Int(255)),
            (kind::ICONST, Lexeme::Int(1000)),
            (kind::FCONST, text("2147483648")),
            (kind::FCONST, text("1.5e-3")),
            (kind::FCONST, text(".5")),
            (kind::FCONST, text("1.")),
            (kind::PARAM, Lexeme::Int(7)),
        ]
    );
    let range: Vec<u16> = tokens("1..2").unwrap().iter().map(|t| t.kind).collect();
    assert_eq!(range, [kind::ICONST, kind::DOT_DOT, kind::ICONST]);
}

#[test]
fn a_wrong_number_says_what_it_is() {
    for (sql, message) in [
        ("123abc", "trailing junk after numeric literal at or near \"123abc\""),
        ("0x0o", "trailing junk after numeric literal at or near \"0x0o\""),
        ("0b", "invalid binary integer at or near \"0b\""),
        ("0o9", "trailing junk after numeric literal at or near \"0o9\""),
        ("0x", "invalid hexadecimal integer at or near \"0x\""),
        ("1_", "trailing junk after numeric literal at or near \"1_\""),
        ("100__000", "trailing junk after numeric literal at or near \"100__000\""),
        ("0.0e+a", "trailing junk after numeric literal at or near \"0.0e+\""),
        ("$1a", "trailing junk after parameter at or near \"$1a\""),
        ("$2147483648", "parameter number too large at or near \"$2147483648\""),
    ] {
        assert_eq!(failure(sql), message, "{sql}");
    }
}

#[test]
fn the_literals_join_their_lines_and_solve_their_escapes() {
    let one = |sql: &str| values(sql).pop().unwrap().1;
    assert_eq!(
        one("'first line'\n'  - next line'\t-- a comment\n\n'  - third line'"),
        text("first line  - next line  - third line")
    );
    assert_eq!(
        one("E'\\x41\\102\\n\\'\\u0043\\U00000044\\ud83d\\ude00'"),
        text("AB\n'CD\u{1f600}")
    );
    assert_eq!(one("$a$ $b$ $ $a$"), text(" $b$ $ "));
    assert_eq!(one("$a$ $$a$"), text(" $"));
    assert_eq!(one("b'01'"), text("b01"));
    assert_eq!(one("X'1F'"), text("x1F"));
    assert_eq!(
        values("U&\"d\\0061t\\+000061\" U&'d!0061t\\' UESCAPE '!'"),
        [(kind::IDENT, text("data")), (kind::SCONST, text("dat\\"))]
    );
    assert_eq!(
        values("n'a'"),
        [(kind::NCHAR, Lexeme::Keyword("nchar")), (kind::SCONST, text("a"))]
    );
}

#[test]
fn a_wrong_literal_says_where() {
    for (sql, message) in [
        ("'abc", "unterminated quoted string at or near \"'abc\""),
        ("\"abc", "unterminated quoted identifier at or near \"\"abc\""),
        ("\"\"", "zero-length delimited identifier at or near \"\"\"\""),
        ("$$abc", "unterminated dollar-quoted string at or near \"$$abc\""),
        ("b'1", "unterminated bit string literal at or near \"b'1\""),
        ("/* /* */", "unterminated /* comment at or near \"/* /* */\""),
        ("U&'wrong: \\db99'", "invalid Unicode surrogate pair"),
        ("U&'wrong: \\061'", "invalid Unicode escape"),
        ("U&'a' UESCAPE '+'", "invalid Unicode escape character at or near \"'+'\""),
        ("U&'a' UESCAPE 1", "UESCAPE must be followed by a simple string literal at or near \"1\""),
        ("E'\\xff'", "invalid byte sequence for encoding \"UTF8\": 0xff"),
    ] {
        assert_eq!(failure(sql), message, "{sql}");
    }
}

#[test]
fn an_operator_ends_before_a_comment_and_before_a_sign() {
    let one = |sql: &str| {
        let all = tokens(sql).unwrap();
        all.iter().map(|t| sql[t.start..t.end].to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(one("a <-- b\n c"), ["a", "<", "c"]);
    assert_eq!(one("a*/*x*/b"), ["a", "*", "b"]);
    assert_eq!(one("1=-1 @-1 *+-2"), ["1", "=", "-", "1", "@-", "1", "*", "+", "-", "2"]);
    assert_eq!(
        one("a<>b!=c=>d:=e::f"),
        ["a", "<>", "b", "!=", "c", "=>", "d", ":=", "e", "::", "f"]
    );
    assert!(failure(&"@".repeat(64)).starts_with("operator too long"));
}

#[test]
fn a_token_ahead_changes_some_words() {
    let kinds = |sql: &str| tokens(sql).unwrap().iter().map(|t| t.kind).collect::<Vec<_>>();
    assert_eq!(kinds("not like")[0], kind::NOT_LA);
    assert_eq!(kinds("not a")[0], kind::NOT);
    assert_eq!(kinds("with time")[0], kind::WITH_LA);
    assert_eq!(kinds("nulls first")[0], kind::NULLS_LA);
    assert_eq!(kinds("format json")[0], kind::FORMAT_LA);
    assert_eq!(kinds("without time")[0], kind::WITHOUT_LA);
}

#[test]
fn a_long_name_is_cut_between_characters_with_a_notice() {
    let kit = Kit::new(&[]);
    let long = format!("{}ññ", "a".repeat(62));
    let mut filter = Filter::new(&long, None);
    let token = filter.next(&kit.session).unwrap();
    assert_eq!(token.value, text(&"a".repeat(62)));
    let notices = kit.notices.borrow();
    let cut = "a".repeat(62);
    assert_eq!(notices[0].message, format!("identifier \"{long}\" will be truncated to \"{cut}\""));
    assert_eq!(notices[0].code, states::NAME_TOO_LONG);
}

#[test]
fn a_quote_after_a_backslash_is_refused_when_the_client_could_hide_it() {
    let read = |kit: &Kit| Filter::new("E'a\\'b'", None).next(&kit.session);
    let mut kit = Kit::new(&[]);
    assert_eq!(read(&kit).unwrap().value, text("a'b"));
    kit.session.guc.set("backslash_quote", "off");
    let error = read(&kit).unwrap_err();
    assert_eq!(error.code, states::NONSTANDARD_USE_OF_ESCAPE_CHARACTER);
    assert_eq!(error.message, "unsafe use of \\' in a string literal");
}
