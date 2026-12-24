//! Cases of the names of the types. The errors, their places and the modifiers are those the reference gives.

use teseladb_rel_catalog::forms::{Form, PgType};
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_core::ids::{pg_collation, pg_type};
use teseladb_rel_core::{Oid, SqlError, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{CoercionContext, ColumnDef, Node, TypeName, Visit};

use super::coerce::type_or_domain_relid;
use super::testing::kit;
use super::type_name::*;
use crate::raw_parse;
use teseladb_rel_nodes::hooks::{Coercer, RawParseMode};
use teseladb_rel_testkit::Kit;

/// The first node of a kind in a statement.
macro_rules! first {
    ($kit:expr, $text:expr, $kind:ident) => {{
        struct Find(Option<teseladb_rel_nodes::$kind>);
        impl teseladb_rel_nodes::Visitor for Find {
            fn node(&mut self, node: &Node) -> teseladb_rel_nodes::Flow {
                if let Node::$kind(found) = node {
                    self.0.get_or_insert_with(|| (**found).clone());
                }
                node.visit_children(self)
            }
        }
        let list = raw_parse(&$kit.session, $text, RawParseMode::Default).unwrap();
        let mut find = Find(None);
        assert!(Node::List(list).visit(&mut find).is_continue());
        find.0.expect("the node")
    }};
}

fn cast(kit: &Kit, text: &str) -> TypeName {
    let cast = first!(kit, text, TypeCast);
    *cast.type_name.expect("the type")
}

fn told(e: &SqlError) -> (&str, &str, Option<u32>) {
    (e.code.as_str(), &e.message, e.fields.position)
}

fn shell(kit: &mut Kit, name: &str) {
    let row = PgType {
        oid: Oid(90_001),
        typname: name.to_owned(),
        typnamespace: PG_PUBLIC_NAMESPACE,
        typlen: 4,
        typtype: pg_type::TYPTYPE_PSEUDO,
        ..PgType::default()
    };
    kit.session.catalog().insert(&mut kit.session, PgType::CATALOG, row.row()).unwrap();
}

#[test]
fn a_wrong_type_says_where() {
    let mut kit = kit();
    shell(&mut kit, "shell028");
    for (text, expected) in [
        ("select 'x'::shell028", ("42704", "type \"shell028\" is only a shell", 13)),
        ("select 1::numeric(10,2,3,4)", ("22023", "invalid NUMERIC type modifier", 11)),
        ("select 1::int4(3)", ("42601", "type modifier is not allowed for type \"int4\"", 11)),
        ("select 1::nosuch.t", ("3F000", "schema \"nosuch\" does not exist", 11)),
        ("select 1::nosuch", ("42704", "type \"nosuch\" does not exist", 11)),
        (
            "select 1::pg_catalog.nosuch[]",
            ("42704", "type \"pg_catalog.nosuch[]\" does not exist", 11),
        ),
    ] {
        let name = cast(&kit, text);
        let error = typename_type(&mut kit.session, &name, Some(text)).unwrap_err();
        assert_eq!(told(&error), (expected.0, expected.1, Some(expected.2)), "{text}");
        let error = typename_type(&mut kit.session, &name, None).unwrap_err();
        assert_eq!(error.fields.position, None);
    }
}

#[test]
fn the_type_of_a_column_is_found_with_a_notice() {
    let mut kit = kit();
    let argument = |kit: &Kit, name: &str| {
        let text = format!("create function f(a {name}%type) returns int language sql as ''");
        let parameter = first!(kit, &text, FunctionParameter);
        (*parameter.arg_type.expect("the type"), text)
    };
    let (name, text) = argument(&kit, "pg_class.relname");
    let found = typename_type(&mut kit.session, &name, Some(&text)).unwrap();
    assert_eq!(found.0.oid, pg_type::NAMEOID);
    let notice = kit.notices.borrow().last().map(|n| n.message.clone());
    assert_eq!(notice.as_deref(), Some("type reference pg_class.relname%TYPE converted to name"));
    for (name, code, message) in [
        ("pg_class.nocol", "42703", "column \"nocol\" of relation \"pg_class\" does not exist"),
        ("a.b.c.d.e", "42601", "improper %TYPE reference (too many dotted names): a.b.c.d.e"),
    ] {
        let (name, text) = argument(&kit, name);
        let error = typename_type(&mut kit.session, &name, Some(&text)).unwrap_err();
        assert_eq!(told(&error), (code, message, Some(21)));
    }
}

#[test]
fn a_text_gives_a_type_and_its_modifier() {
    let mut kit = kit();
    let mut read = |text: &str, missing_ok| parse_type_string(&mut kit.session, text, missing_ok);
    assert_eq!(read("numeric(10,2)", false).unwrap(), (pg_type::NUMERICOID, 655_366));
    assert_eq!(read("integer[]", false).unwrap(), (pg_type::INT4ARRAYOID, -1));
    assert_eq!(read("character varying", false).unwrap(), (pg_type::VARCHAROID, -1));
    let error = read("int4 int4", false).unwrap_err();
    assert_eq!(told(&error), ("42601", "syntax error at or near \"int4\"", Some(6)));
    assert_eq!(error.fields.context, ["invalid type name \"int4 int4\""]);
    for text in ["setof int4", "   "] {
        let error = read(text, false).unwrap_err();
        assert_eq!(told(&error), ("42601", &*format!("invalid type name \"{text}\""), None));
        assert!(error.fields.context.is_empty());
    }
    assert_eq!(read("nosuch.x", false).unwrap_err().code, states::UNDEFINED_SCHEMA);
    let error = read("nosuch.x", true).unwrap_err();
    assert_eq!(told(&error), ("42704", "type \"nosuch.x\" does not exist", None));
}

#[test]
fn a_column_takes_the_collation_written_or_that_of_its_type() {
    let mut kit = kit();
    let mut collation = |text: &str, type_oid| {
        let column: ColumnDef = first!(kit, text, ColumnDef);
        column_def_collation(&mut kit.session, &column, type_oid, Some(text))
    };
    let text = "create table t (a text collate \"C\")";
    assert_eq!(collation(text, pg_type::TEXTOID).unwrap(), pg_collation::C_COLLATION_OID);
    let error = collation(text, pg_type::INT4OID).unwrap_err();
    let message = "collations are not supported by type integer";
    assert_eq!(told(&error), ("42804", message, Some(24)));
    let plain = "create table t (a text)";
    let of_type = collation(plain, pg_type::TEXTOID).unwrap();
    assert_eq!(of_type, pg_collation::DEFAULT_COLLATION_OID);
    assert_eq!(collation(plain, pg_type::INT4OID).unwrap(), Oid::INVALID);
    let error = collation("create table t (a text collate nocoll)", pg_type::TEXTOID).unwrap_err();
    let message = "collation \"nocoll\" for encoding \"UTF8\" does not exist";
    assert_eq!(told(&error), ("42704", message, Some(24)));
}

#[test]
fn a_text_becomes_a_value_of_a_type() {
    let mut kit = kit();
    let s = &mut kit.session;
    let int4 = teseladb_rel_catalog::lsyscache::get_type(s, pg_type::INT4OID).unwrap();
    assert_eq!(string_type_datum(s, &int4, Some("42"), -1).unwrap(), Some(42.into()));
    assert_eq!(string_type_datum(s, &int4, None, -1).unwrap(), None);
    assert_eq!(string_type_datum(s, &int4, Some("x"), -1).unwrap_err().code.as_str(), "22P02");
    assert_eq!(type_or_domain_relid(s, pg_type::INT4OID).unwrap(), Oid::INVALID);
    let name = string_to_type_name(s, "integer[]").unwrap();
    let list = [Node::from(name), Node::from(string_to_type_name(s, "a.b").unwrap())];
    assert_eq!(type_name_list_to_string(s, &list).unwrap(), "pg_catalog.int4[],a.b");
}

#[test]
fn a_name_read_is_found_and_written() {
    let mut kit = kit();
    shell(&mut kit, "shell028");
    let s = &mut kit.session;
    for (text, written, found) in [
        ("numeric(10,2)", "pg_catalog.numeric", Some((pg_type::NUMERICOID, 655_366))),
        ("shell028", "shell028", Some((Oid(90_001), -1))),
        ("nosuch[]", "nosuch[]", None),
    ] {
        let name = string_to_type_name(s, text).unwrap();
        assert_eq!(type_text(&name), written);
        assert_eq!(find_type(s, &name).unwrap(), found);
    }
}

#[test]
fn a_session_has_the_stages_and_the_conversions() {
    let mut kit = kit();
    let s = &mut kit.session;
    crate::prepare(s);
    let stages = *s.slot::<Pipeline>();
    assert_eq!((stages.parse)(s, "select 1; select 2").unwrap().len(), 2);
    let name = (stages.parse_type)(s, "integer").unwrap();
    assert_eq!((stages.find_type)(s, &name).unwrap(), Some((pg_type::INT4OID, -1)));
    assert_eq!((stages.type_text)(&name), "pg_catalog.int4");
    let Coercer(coerce) = *s.slot::<Coercer>();
    let one = Node::from(super::build::int4_const(1));
    let mut to = |oid, context| {
        coerce(s, one.clone(), pg_type::INT4OID, (oid, -1), context).unwrap().is_some()
    };
    assert!(to(pg_type::INT8OID, CoercionContext::CoercionImplicit));
    assert!(!to(pg_type::TEXTOID, CoercionContext::CoercionImplicit));
    assert!(to(pg_type::TEXTOID, CoercionContext::CoercionAssignment));
    assert!(to(pg_type::POINTOID, CoercionContext::CoercionPlpgsql));
}
