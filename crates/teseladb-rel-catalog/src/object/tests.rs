//! The objects of a new cluster are found by what `pg_identify_object_as_address` gives of them, and the messages are those
//! of the reference.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::F_PG_GET_OBJECT_ADDRESS;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, PgFn, Row, Session, SqlResult, record};
use teseladb_rel_nodes::{Node, ObjectType, TypeName};
use teseladb_rel_testkit::Kit;

use super::address::type_oid;
use super::{Search, object_address};
use crate::testing::{index, kit_with, names, table};

fn kit() -> Kit {
    let oidin: PgFn = |_, c| Ok(c.arg_str(0)?.parse().ok().map(|n| Oid(n).into()));
    let mut kit = kit_with(&[crate::describe::functions(), vec![("oidin", oidin)]].concat());
    names(&mut kit.session);
    kit
}

fn texts(values: &[&str]) -> Datum {
    let layout = ElementLayout::builtin(pg_type::TEXTOID).unwrap();
    let values = values.iter().map(|v| (*v != "NULL").then(|| Datum::from(*v))).collect();
    Array::vector(pg_type::TEXTOID, values).to_datum(layout).unwrap()
}

fn address(s: &mut Session, kind: &str, names: &[&str], args: &[&str]) -> SqlResult<Row> {
    let args = [Some(kind.into()), Some(texts(names)), Some(texts(args))];
    let row = s.call(F_PG_GET_OBJECT_ADDRESS, Oid::INVALID, &args)?.unwrap();
    record::deform(s, &row).map(|(_, row)| row)
}

/// The elements of an array as it is written.
fn elements(text: &str) -> Vec<String> {
    let (mut out, mut quoted, mut escaped) = (vec![String::new()], false, false);
    for c in text[1..text.len() - 1].chars() {
        match c {
            _ if escaped => {
                out.last_mut().unwrap().push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    if text == "{}" { Vec::new() } else { out }
}

#[test]
fn an_object_is_found_by_its_address() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut found = 0;
    for line in include_str!("../../testdata/described.tsv").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let (names, args) = (elements(fields[8]), elements(fields[9]));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        // An operator is found by its two sides, so one of a single side is not found.
        if fields[4] == "operator" && args.len() == 1 {
            continue;
        }
        // Some kinds, such as the columns of an index, cannot be found by their names.
        let row = match address(s, fields[4], &names, &args) {
            Err(error) if error.message.starts_with("unsupported object type") => continue,
            row => row.unwrap_or_else(|e| panic!("{line}: {}", e.message)),
        };
        assert_eq!(row.oid(1).unwrap().to_string(), fields[0], "{line}");
        assert_eq!(row.oid(2).unwrap().to_string(), fields[1], "{line}");
        found += 1;
    }
    assert!(found > 250, "{found}");
}

#[test]
fn an_address_that_is_not_one_says_why() {
    let mut kit = kit();
    let s = &mut kit.session;
    table(s, "t", &[("a", pg_type::INT4OID)]);
    for line in include_str!("../../testdata/addresses.tsv").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let (names, args) = (elements(fields[1]), elements(fields[2]));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let error = address(s, fields[0], &names, &args).unwrap_err();
        let code = String::from_utf8_lossy(&error.code.0);
        assert_eq!((&*code, &*error.message), (fields[3], fields[4]), "{line}");
    }
}

#[test]
fn what_may_not_be_there_has_no_identifier() {
    let mut kit = kit();
    let s = &mut kit.session;
    let t = table(s, "t", &[("a", pg_type::INT4OID)]);
    let i = index(s, t, "i", &[1], false);
    let how = Search { lock: 1, missing_ok: true };
    let name = |names: &[&str]| Node::List(names.iter().map(|n| Node::string(*n)).collect());
    let cases = [
        (ObjectType::ObjectTable, name(&["t"]), t),
        (ObjectType::ObjectIndex, name(&["public", "i"]), i),
        (ObjectType::ObjectTable, name(&["nope", "t"]), Oid::INVALID),
        (ObjectType::ObjectTrigger, name(&["nope", "x"]), Oid::INVALID),
        (ObjectType::ObjectPolicy, name(&["t", "x"]), Oid::INVALID),
        (ObjectType::ObjectSchema, Node::string("nope"), Oid::INVALID),
        (ObjectType::ObjectCollation, name(&["nope"]), Oid::INVALID),
    ];
    for (kind, object, want) in cases {
        assert_eq!(object_address(s, kind, &object, how).unwrap().address.object, want);
    }
    let column = object_address(s, ObjectType::ObjectColumn, &name(&["t", "a"]), how).unwrap();
    assert_eq!((column.relation, column.address.sub), (t, 1));
}

/// A type may not be there because its schema is not, and then it is no error only for who says so.
#[test]
fn a_type_that_may_not_be_there_can_lack_its_schema_or_its_column() {
    let mut kit = kit();
    let s = &mut kit.session;
    table(s, "t", &[("a", pg_type::INT4OID)]);
    let written = |text: &str| {
        let (text, bounds) = match text.strip_suffix("[]") {
            Some(element) => (element, vec![Node::Integer(-1)]),
            None => (text, Vec::new()),
        };
        let (text, pct_type) = match text.strip_suffix("%TYPE") {
            Some(column) => (column, true),
            None => (text, false),
        };
        let names = text.split('.').map(Node::string).collect();
        TypeName { names, pct_type, array_bounds: bounds, ..TypeName::default() }
    };
    for text in ["nope", "nope[]", "nope.a", "nope.a[]", "nope.a%TYPE", "nope.t.a%TYPE", "t.b%TYPE"]
    {
        assert_eq!(type_oid(s, &written(text), true).unwrap(), Oid::INVALID, "{text}");
    }
    assert_eq!(type_oid(s, &written("pg_catalog.int4"), true).unwrap(), pg_type::INT4OID);
    for (text, error) in
        [("nope", "type \"nope\" does not exist"), ("nope.a", "schema \"nope\" does not exist")]
    {
        assert_eq!(type_oid(s, &written(text), false).unwrap_err().message, error);
    }
    let named = |text: &str| {
        let kind = ObjectType::ObjectType;
        let object = Node::TypeName(Box::new(written(text)));
        (kind, object)
    };
    let (kind, object) = named("nope.a");
    let found = object_address(s, kind, &object, Search { lock: 1, missing_ok: true });
    assert_eq!(found.unwrap().address.object, Oid::INVALID);
    let found = object_address(s, kind, &object, Search { lock: 1, missing_ok: false });
    assert_eq!(found.unwrap_err().message, "schema \"nope\" does not exist");
}
