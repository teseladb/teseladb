use teseladb_rel_core::states;
use teseladb_rel_testkit::Kit;

use super::*;

struct OneField;

impl Fields for OneField {
    fn field(&mut self, record: usize, _: &str) -> usize {
        record + 100
    }
}

fn read(lexer: &mut Lexer<'_>, s: &Session) -> SqlResult<Vec<Tok>> {
    let mut out = Vec::new();
    loop {
        match lexer.next(s, &mut OneField)? {
            Tok::End => return Ok(out),
            tok => out.push(tok),
        }
    }
}

fn tokens(text: &str) -> SqlResult<Vec<Tok>> {
    let kit = Kit::new(&[]);
    read(&mut Lexer::new(text), &kit.session)
}

fn word(name: &str) -> Tok {
    Tok::Word { name: name.into(), quoted: false }
}

#[test]
fn the_words_are_in_order() {
    assert!(UNRESERVED.is_sorted());
    assert!(unreserved("strict") && !unreserved("loop"));
}

#[test]
fn the_tokens_of_a_text() {
    let text = "FOR i IN 1..10 -- x\n /* a /* b */ c */ := => :: << >> <= # $$a'b$$";
    let expected = [
        Tok::Kw("for"),
        word("i"),
        Tok::Kw("in"),
        Tok::Int(1),
        Tok::DotDot,
        Tok::Int(10),
        Tok::ColonEquals,
        Tok::EqualsGreater,
        Tok::TypeCast,
        Tok::LessLess,
        Tok::GreaterGreater,
        Tok::Other,
        Tok::Char('#'),
        Tok::Text("a'b".into()),
    ];
    assert_eq!(tokens(text).unwrap(), expected);
    let numbers = tokens("1_000 0x1F 1.5 1e3 .5 99999999999").unwrap();
    let other = Tok::Other;
    let expected =
        [Tok::Int(1000), Tok::Int(31), other.clone(), other.clone(), other.clone(), other];
    assert_eq!(numbers, expected);
    // A sign does not join an operator of the standard.
    assert_eq!(tokens("=-1").unwrap(), [Tok::Char('='), Tok::Char('-'), Tok::Int(1)]);
    assert_eq!(tokens("@-1").unwrap(), [Tok::Other, Tok::Int(1)]);
}

#[test]
fn the_texts_and_the_names_between_quotes() {
    let texts = tokens("'it''s' 'a'\n 'b' E'\\x41\\101\\u00f1\\n\\'' $t$ $$ $t$").unwrap();
    let expected = ["it's", "ab", "AAñ\n'", " $$ "];
    assert_eq!(texts, expected.map(|t| Tok::Text(t.into())));
    let quoted = |name: &str| Tok::Word { name: name.into(), quoted: true };
    let names = tokens("\"Loop\" \"a\"\"b\" Año").unwrap();
    assert_eq!(names, [quoted("Loop"), quoted("a\"b"), word("año")]);
}

#[test]
fn the_errors_say_where_they_are() {
    let fails = |text: &str| {
        let e = tokens(text).unwrap_err();
        assert_eq!(e.code, states::SYNTAX_ERROR);
        (e.message, e.fields.internal_position.unwrap())
    };
    assert_eq!(fails("a 'b"), ("unterminated quoted string at or near \"'b\"".into(), 3));
    assert_eq!(fails("ñ /* b"), ("unterminated /* comment at or near \"/* b\"".into(), 3));
    assert_eq!(fails("1a"), ("trailing junk after numeric literal at or near \"1a\"".into(), 1));
    assert_eq!(fails("$1a"), ("trailing junk after parameter at or near \"$1a\"".into(), 1));
    assert_eq!(fails("\"\""), ("zero-length delimited identifier at or near \"\"\"\"".into(), 1));
    assert_eq!(fails("$$ a"), ("unterminated dollar-quoted string at or near \"$$ a\"".into(), 1));
}

#[test]
fn a_long_name_is_cut_with_a_notice() {
    let kit = Kit::new(&[]);
    let (long, cut) = ("a".repeat(70), "a".repeat(63));
    let found = read(&mut Lexer::new(&long), &kit.session).unwrap();
    assert_eq!(found, [word(&cut)]);
    let notices = kit.notices.borrow();
    assert_eq!(notices[0].code, states::NAME_TOO_LONG);
    let expected = format!("identifier \"{long}\" will be truncated to \"{cut}\"");
    assert_eq!(notices[0].message, expected);
}

fn with_names(text: &str) -> Lexer<'_> {
    let mut lexer = Lexer::new(text);
    lexer.names.push(Some("f"), Named::Block);
    lexer.names.add(Named::Var(1), "x");
    lexer.names.add(Named::Rec(2), "r");
    lexer.names.add(Named::Var(3), "$1");
    lexer
}

fn var(number: usize, names: &[&str]) -> Tok {
    let names = names.iter().map(|n| (*n).into()).collect();
    Tok::Var(VarRef { number, names, quoted: false })
}

#[test]
fn the_variables_are_found_where_the_language_looks_for_them() {
    let kit = Kit::new(&[]);
    let text = "; x := x; x y; f.x r.a f.r.b f.r t.u $1";
    let found = read(&mut with_names(text), &kit.session).unwrap();
    let semi = Tok::Char(';');
    let expected = [
        semi.clone(),
        var(1, &["x"]),
        Tok::ColonEquals,
        var(1, &["x"]),
        semi.clone(),
        // Not assigned to, so it starts a statement of SQL.
        word("x"),
        word("y"),
        semi,
        // `f` starts the statement, but a name of several parts is always looked for.
        var(1, &["f", "x"]),
        var(102, &["r", "a"]),
        var(102, &["f", "r", "b"]),
        var(2, &["f", "r"]),
        Tok::Words(vec!["t".into(), "u".into()]),
        var(3, &["$1"]),
    ];
    assert_eq!(found, expected);
}

#[test]
fn the_names_are_not_looked_for_in_declarations_and_hardly_in_expressions() {
    let kit = Kit::new(&[]);
    let mut lexer = with_names("x r.a");
    lexer.lookup = Lookup::Declare;
    let found = read(&mut lexer, &kit.session).unwrap();
    assert_eq!(found, [word("x"), Tok::Words(vec!["r".into(), "a".into()])]);
    let mut lexer = with_names("x r.a");
    lexer.lookup = Lookup::Expression;
    let found = read(&mut lexer, &kit.session).unwrap();
    assert_eq!(found, [word("x"), var(102, &["r", "a"])]);
}

#[test]
fn the_lines_go_forward_and_back() {
    let mut lexer = Lexer::new("a\nb\nc");
    assert_eq!((lexer.line_of(4), lexer.line_of(1), lexer.latest_line()), (3, 1, 1));
}
