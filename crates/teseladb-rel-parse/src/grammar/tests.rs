//! Cases of the loop: how deep a text can go, the texts that are not statements and where an error is.

use teseladb_rel_nodes::hooks::ParseContext;
use teseladb_rel_nodes::{BoolExprType, RawStmt};
use teseladb_rel_testkit::Kit;

use super::*;

fn read(text: &str, mode: RawParseMode) -> SqlResult<Vec<Node>> {
    raw_parse(&Kit::new(&[]).session, text, mode)
}

fn statement(text: &str) -> SqlResult<Vec<Node>> {
    read(text, RawParseMode::Default)
}

#[test]
fn a_text_has_the_statements_between_its_semicolons() {
    let places = |text: &str| -> Vec<(i32, i32)> {
        let list = statement(text).unwrap();
        list.iter()
            .map(|n| match n {
                Node::RawStmt(n) => (n.stmt_location, n.stmt_len),
                n => panic!("{}", n.tag()),
            })
            .collect()
    };
    assert_eq!(places("select 1; ;; select 2"), [(0, 8), (13, 0)]);
    assert_eq!(places(""), []);
    assert_eq!(places(" -- nothing\n"), []);
}

#[test]
fn a_text_too_deep_is_refused_before_the_stack_ends() {
    let deep = [
        format!("select {}1{}", "(".repeat(5_000), ")".repeat(5_000)),
        format!("select {}1", "(".repeat(20_000)),
        format!("select 1{}", "+1".repeat(5_000)),
        format!("select 1{}", " union select 1".repeat(5_000)),
        format!("select {}1", "- ".repeat(9_000)),
    ];
    for text in deep {
        let error = statement(&text).unwrap_err();
        assert_eq!(error.code, states::STATEMENT_TOO_COMPLEX, "{}", &text[..20]);
    }
}

#[test]
fn a_long_list_is_not_deep() {
    let list = statement(&format!("select 1 in (1{})", ",1".repeat(50_000))).unwrap();
    assert_eq!(list.len(), 1);
    let list = read(&format!("a{}", " and a".repeat(50_000)), RawParseMode::PlpgsqlExpr).unwrap();
    let [Node::RawStmt(raw)] = &list[..] else { panic!("one statement") };
    let Some(Node::SelectStmt(select)) = &raw.stmt else { panic!("an expression is a query") };
    let [Node::ResTarget(target)] = &select.target_list[..] else { panic!("one column") };
    let Some(Node::BoolExpr(all)) = &target.val else { panic!("one AND") };
    assert_eq!((all.boolop, all.args.len()), (BoolExprType::AndExpr, 50_001));
    assert_eq!(statement(&"select 1;".repeat(20_000)).unwrap().len(), 20_000);
    // A client can send as many rows as parameters a statement takes.
    let list = statement(&format!("values (1){}", ", (1)".repeat(65_534))).unwrap();
    let [Node::RawStmt(raw)] = &list[..] else { panic!("one statement") };
    let Some(Node::SelectStmt(values)) = &raw.stmt else { panic!("VALUES is a query") };
    assert_eq!(values.values_lists.len(), 65_535);
}

#[test]
fn each_mode_reads_its_own_text() {
    assert!(matches!(
        read("numeric(10,2)[]", RawParseMode::TypeName).unwrap()[..],
        [Node::TypeName(_)]
    ));
    assert!(matches!(read("a + 1", RawParseMode::PlpgsqlExpr).unwrap()[..], [Node::RawStmt(_)]));
    for (mode, names) in [
        (RawParseMode::PlpgsqlAssign1, 1),
        (RawParseMode::PlpgsqlAssign2, 2),
        (RawParseMode::PlpgsqlAssign3, 3),
    ] {
        let list = read("a.b.c[1] := 2", mode).unwrap();
        let [Node::RawStmt(raw)] = &list[..] else { panic!("{list:?}") };
        let Some(Node::PLAssignStmt(assign)) = &raw.stmt else { panic!("{raw:?}") };
        assert_eq!(assign.nnames, names);
    }
    assert!(read("a := 1", RawParseMode::Default).is_err());
    assert_eq!(read("int4 int4", RawParseMode::TypeName).unwrap_err().code, states::SYNTAX_ERROR);
}

#[test]
fn the_context_of_the_session_says_what_a_text_is() {
    let mut kit = Kit::new(&[]);
    let context = ParseContext { mode: RawParseMode::TypeName, hooks: None };
    let list = context.scope(&mut kit.session, |s| crate::parse(s, "text[]")).unwrap();
    assert!(matches!(&list[..], [RawStmt { stmt: Some(Node::TypeName(_)), .. }]));
    assert_eq!(crate::parse(&mut kit.session, "text[]").unwrap_err().code, states::SYNTAX_ERROR);
}

#[test]
fn an_error_shows_the_token_and_its_character() {
    for (text, message, position) in [
        ("select 'ñ' frm t x", "syntax error at or near \"t\"", Some(16)),
        ("select (", "syntax error at end of input", Some(9)),
        ("select a = b = c", "syntax error at or near \"=\"", Some(14)),
        ("select ,", "syntax error at or near \",\"", Some(8)),
    ] {
        let error = statement(text).unwrap_err();
        assert_eq!((error.message.as_str(), error.fields.position), (message, position));
    }
    assert_eq!(statement("select").unwrap().len(), 1, "a list of columns can be empty");
}
