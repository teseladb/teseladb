//! Cases of the choice of a function and of an operator. The answers are those of the reference: `data/choices.txt` has
//! the one it takes for each pair of types, `?` when there is none, `*` when there is doubt and `c` when it is a conversion.

use teseladb_rel_catalog::forms::{Form, PgType};
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::lsyscache::get_type;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError};
use teseladb_rel_nodes::{Const, Node, ObjectType, ObjectWithArgs};

use super::*;
use crate::analyze::oper::{binary_operator, lookup_operator_with_args, prefix_operator};
use crate::analyze::state::ParseState;
use crate::analyze::testing::kit;
use crate::analyze::type_name::parse_type_string;
use crate::raw_parse;
use teseladb_rel_nodes::hooks::RawParseMode;

const CHOICES: &str = include_str!("data/choices.txt");

fn told(result: Result<Option<Oid>, SqlError>) -> String {
    match result {
        Ok(Some(oid)) => oid.to_string(),
        Ok(None) => "c".to_owned(),
        Err(e) if e.message.contains("does not exist") => "?".to_owned(),
        Err(e) if e.message.contains("is not unique") => "*".to_owned(),
        Err(e) => panic!("{e:?}"),
    }
}

fn function(s: &mut Session, name: &str, types: &[Oid]) -> String {
    let null = |oid: &Oid| Node::from(Const { consttype: *oid, ..Const::default() });
    let mut args: Vec<Node> = types.iter().map(null).collect();
    let shape = CallShape { expand_variadic: true, expand_defaults: true, ..CallShape::default() };
    match function_detail(s, &[Node::string(name)], &mut args, types, shape).unwrap() {
        FuncDetail::NotFound(_) => "?".to_owned(),
        FuncDetail::Multiple => "*".to_owned(),
        FuncDetail::Coercion(_) => "c".to_owned(),
        FuncDetail::Found(found) => found.oid.to_string(),
    }
}

#[test]
fn the_choice_is_that_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    let domain = PgType {
        oid: Oid(90_002),
        typname: "domain028".to_owned(),
        typtype: t::TYPTYPE_DOMAIN,
        typnamespace: PG_PUBLIC_NAMESPACE,
        typbasetype: t::INT4OID,
        typtypmod: -1,
        ..get_type(s, t::INT4OID).unwrap()
    };
    s.catalog().insert(s, PgType::CATALOG, domain.row()).unwrap();
    let mut lines = CHOICES.lines();
    let names: Vec<&str> = lines.next().unwrap().split(' ').skip(1).collect();
    let types: Vec<Oid> =
        names.iter().map(|name| parse_type_string(s, name, false).unwrap().0).collect();
    let mut seen = 0;
    for line in lines {
        let mut words = line.split(' ');
        let mut word = || words.next().unwrap();
        let (kind, name, left) = (word(), word(), word());
        let left = names.iter().position(|n| *n == left).map(|n| types[n]);
        let mut place = 0;
        for word in words {
            let (answer, count) = match word.split_once('x') {
                Some((answer, count)) => (answer, count.parse().unwrap()),
                None => (word, 1),
            };
            for right in &types[place..place + count] {
                let p = ParseState::default();
                let schema = [Node::string("pg_catalog"), Node::string(name)];
                let given = match (kind, left) {
                    ("b", Some(left)) => told(
                        binary_operator(s, &p, &schema, (left, *right), false, -1)
                            .map(|o| o.map(|o| o.oid)),
                    ),
                    ("p", _) => told(
                        prefix_operator(s, &p, &schema, *right, false, -1)
                            .map(|o| o.map(|o| o.oid)),
                    ),
                    (_, Some(left)) => function(s, name, &[left, *right]),
                    (_, None) => function(s, name, &[*right]),
                };
                // The reference finds another error after the choice.
                if answer != "~" {
                    assert_eq!(given, answer, "{kind} {name} {left:?} {right}");
                    seen += 1;
                }
            }
            place += count;
        }
        assert_eq!(place, types.len());
    }
    assert!(seen > 39_000, "{seen}");
}

fn dropped(s: &mut Session, text: &str) -> Result<Oid, SqlError> {
    let list = raw_parse(s, text, RawParseMode::Default).unwrap();
    let Some(Node::RawStmt(statement)) = list.into_iter().next() else { panic!("no statement") };
    let Some(Node::DropStmt(drop)) = statement.stmt else { panic!("not a drop") };
    let Some(Node::ObjectWithArgs(object)) = drop.objects.first() else { panic!("no object") };
    let object: &ObjectWithArgs = object;
    match drop.remove_type {
        ObjectType::ObjectOperator => lookup_operator_with_args(s, object, false),
        kind => lookup_function_with_args(s, kind, object, false),
    }
}

#[test]
fn a_command_finds_its_function_or_says_why_not() {
    let mut kit = kit();
    let s = &mut kit.session;
    let hint =
        |what: &str| format!("Specify the argument list to select the {what} unambiguously.");
    for (text, code, message, advice) in [
        ("function nosuch028", "42883", "could not find a function named \"nosuch028\"", None),
        ("function nosuch028(int4)", "42883", "function nosuch028(integer) does not exist", None),
        ("function abs", "42725", "function name \"abs\" is not unique", Some("function")),
        (
            "function pg_catalog.abs(text)",
            "42883",
            "function pg_catalog.abs(text) does not exist",
            None,
        ),
        ("procedure abs(int4)", "42809", "abs(integer) is not a procedure", None),
        ("procedure nosuch028", "42883", "could not find a procedure named \"nosuch028\"", None),
        ("procedure nosuch028(int4)", "42883", "procedure nosuch028(integer) does not exist", None),
        ("aggregate abs(int4)", "42809", "function abs(integer) is not an aggregate", None),
        ("aggregate nosuch028(*)", "42883", "aggregate nosuch028(*) does not exist", None),
        (
            "aggregate nosuch028(int4, text)",
            "42883",
            "aggregate nosuch028(integer, text) does not exist",
            None,
        ),
        ("routine nosuch028(int4)", "42883", "function nosuch028(integer) does not exist", None),
        ("routine abs", "42725", "routine name \"abs\" is not unique", Some("routine")),
        (
            "operator === (int4, int4)",
            "42883",
            "operator does not exist: integer === integer",
            None,
        ),
        (
            "operator pg_catalog.- (none, text)",
            "42883",
            "operator does not exist: pg_catalog.- text",
            None,
        ),
    ] {
        let error = dropped(s, &format!("drop {text}")).unwrap_err();
        assert_eq!((error.code.as_str(), &*error.message), (code, message), "{text}");
        assert_eq!(error.fields.hint, advice.map(hint), "{text}");
    }
    assert_eq!(dropped(s, "drop function abs(int4)").unwrap(), Oid(1397));
    assert_eq!(dropped(s, "drop aggregate sum(int4)").unwrap(), Oid(2108));
    assert_eq!(dropped(s, "drop operator + (int4, int4)").unwrap(), Oid(551));
    let name = [Node::string("abs")];
    assert_eq!(lookup_function(s, &name, Some(&[t::INT8OID]), false).unwrap(), Oid(1396));
    assert_eq!(lookup_function(s, &name, Some(&[t::TEXTOID]), true).unwrap(), Oid::INVALID);
}

#[test]
fn an_operator_that_is_not_found_says_how_far_the_search_went() {
    let mut kit = kit();
    let s = &mut kit.session;
    let text = "select 1 === 2";
    let p = ParseState { text: Some(text), ..ParseState::default() };
    let mut find = |name: &[&str], left, right| {
        let name: Vec<Node> = name.iter().map(|n| Node::string(*n)).collect();
        let found = match left {
            Some(left) => binary_operator(s, &p, &name, (left, right), false, 9),
            None => prefix_operator(s, &p, &name, right, false, 9),
        };
        let e = found.map(|_| ()).unwrap_err();
        let (detail, hint) =
            (e.fields.detail.unwrap_or_default(), e.fields.hint.unwrap_or_default());
        assert_eq!(e.fields.position, Some(10));
        (e.message, detail, hint)
    };
    let own = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    let int = Some(t::INT4OID);
    assert_eq!(
        find(&["==="], int, t::INT4OID),
        own(
            "operator does not exist: integer === integer",
            "There is no operator of that name.",
            ""
        )
    );
    assert_eq!(
        find(&["<->"], int, t::TEXTOID),
        own(
            "operator does not exist: integer <-> text",
            "No operator of that name accepts the given argument types.",
            "You might need to add explicit type casts."
        )
    );
    assert_eq!(
        find(&["-"], None, t::TEXTOID),
        own(
            "operator does not exist: - text",
            "No operator of that name accepts the given argument type.",
            "You might need to add an explicit type cast."
        )
    );
    assert_eq!(
        find(&["+"], Some(t::UNKNOWNOID), t::UNKNOWNOID),
        own(
            "operator is not unique: unknown + unknown",
            "Could not choose a best candidate operator.",
            "You might need to add explicit type casts."
        )
    );
    assert_eq!(
        find(&["nosuch028", "+"], int, t::INT4OID),
        own("schema \"nosuch028\" does not exist", "", "")
    );
}
