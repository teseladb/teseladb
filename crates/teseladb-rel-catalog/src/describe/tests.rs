//! What describes an object, against a cluster of the reference with nothing in it: `testdata/described.tsv`.

use super::*;
use crate::object::ObjectAddress;
use crate::testing::{kit_with, role, table};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_authid, pg_class, pg_constraint, pg_proc, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult, record, states};
use teseladb_rel_testkit::Kit;

fn kit() -> Kit {
    kit_with(&functions())
}

fn call(s: &mut Session, function: Oid, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let args: Vec<_> = args.iter().cloned().map(Some).collect();
    s.call(function, Oid::INVALID, &args)
}

/// An array of texts as the reference writes it.
fn written(array: &Datum) -> String {
    let layout = ElementLayout::builtin(pg_type::TEXTOID).unwrap();
    let quote = |t: &str| {
        let plain = !t.is_empty() && !t.contains(|c: char| " ,{}\"\\".contains(c));
        if plain { t.to_owned() } else { format!("\"{}\"", t.replace('"', "\\\"")) }
    };
    let values = Array::from_datum(array, layout).unwrap().values;
    let values: Vec<_> = values.iter().flatten().map(|v| quote(v.as_str().unwrap())).collect();
    format!("{{{}}}", values.join(","))
}

#[test]
fn the_objects_of_a_new_cluster_are_described_as_in_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    for line in include_str!("../../testdata/described.tsv").lines() {
        let want: Vec<&str> = line.split('\t').collect();
        let number = |n: usize| want[n].parse::<u32>().unwrap();
        let args = [Oid(number(0)).into(), Oid(number(1)).into(), (number(2) as i32).into()];
        let text = call(s, f::F_PG_DESCRIBE_OBJECT, &args).unwrap();
        assert_eq!(text.as_ref().map(|t| t.as_str().unwrap()), Some(want[3]), "{line}");
        let row = call(s, f::F_PG_IDENTIFY_OBJECT, &args).unwrap().unwrap();
        let row = record::deform(s, &row).unwrap().1;
        let got: Vec<_> =
            row.0.iter().map(|v| v.as_ref().map_or("<>", |v| v.as_str().unwrap())).collect();
        assert_eq!(got, want[4..8], "{line}");
        let row = call(s, f::F_PG_IDENTIFY_OBJECT_AS_ADDRESS, &args).unwrap().unwrap();
        let row = record::deform(s, &row).unwrap().1;
        assert_eq!(row.str(1).unwrap(), want[4], "{line}");
        assert_eq!(written(row.need(2).unwrap()), want[8], "{line}");
        assert_eq!(written(row.need(3).unwrap()), want[9], "{line}");
    }
}

#[test]
fn a_constraint_is_named_with_its_table() {
    let mut kit = kit();
    let s = &mut kit.session;
    let catalog = pg_constraint::CONSTRAINT_RELATION_ID;
    let filter = [(pg_constraint::CONNAME, "pg_attribute_relid_attnum_index".into())];
    let oid = s.catalog().scan(s, catalog, &filter).unwrap()[0].oid(1).unwrap();
    let of = ObjectAddress::new(catalog, oid);
    let text = description(s, of, false).unwrap().unwrap();
    assert_eq!(text, "constraint pg_attribute_relid_attnum_index on table pg_attribute");
    let found = identity(s, of, false).unwrap().unwrap();
    assert_eq!(found.text, "pg_attribute_relid_attnum_index on pg_catalog.pg_attribute");
    let names = ["pg_catalog", "pg_attribute", "pg_attribute_relid_attnum_index"];
    assert_eq!(found.names, names);
}

#[test]
fn what_is_not_there_has_no_description_unless_it_has_to_be() {
    let mut kit = kit();
    let s = &mut kit.session;
    let nowhere = Oid(4_000_000);
    let zero = [Oid::INVALID.into(), Oid::INVALID.into(), 0.into()];
    assert_eq!(call(s, f::F_PG_DESCRIBE_OBJECT, &zero).unwrap(), None);
    let table = ObjectAddress::new(pg_class::RELATION_RELATION_ID, nowhere);
    assert_eq!(description(s, table, true).unwrap(), None);
    let error = description(s, table, false).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for relation 4000000");
    let role = ObjectAddress::new(pg_authid::AUTH_ID_RELATION_ID, nowhere);
    let error = description(s, role, false).unwrap_err();
    assert_eq!(
        (error.code, &*error.message),
        (states::UNDEFINED_OBJECT, "invalid role OID: 4000000")
    );
    let error = description(s, ObjectAddress::new(nowhere, nowhere), true).unwrap_err();
    assert_eq!(error.message, "unsupported object class: 4000000");
    let routine = ObjectAddress::new(pg_proc::PROCEDURE_RELATION_ID, nowhere);
    assert_eq!(object_type(s, routine, true).unwrap(), "routine");
}

#[test]
fn a_table_of_the_path_is_named_alone_and_its_identity_has_the_schema() {
    let mut kit = kit();
    let s = &mut kit.session;
    let oid = table(s, "Big table", &[("a b", pg_type::INT4OID)]);
    let column = ObjectAddress::column(oid, 1);
    let text = description(s, column, false).unwrap().unwrap();
    assert_eq!(text, "column a b of table \"Big table\"");
    let found = identity(s, column, false).unwrap().unwrap();
    assert_eq!(found.text, "public.\"Big table\".\"a b\"");
    assert_eq!(found.names, ["public", "Big table", "a b"]);
    assert_eq!(object_type(s, column, false).unwrap(), "table column");
}

#[test]
fn the_types_of_names_read_and_write_objects() {
    use regtypes::{Reg, read, write};
    let mut kit = kit();
    let s = &mut kit.session;
    role(s, Oid(20_000), "Ann", false);
    let oid = table(s, "t", &[("a", pg_type::INT4OID)]);
    let cases = [
        (Reg::Class, "t", oid, "t"),
        (Reg::Class, " public . t ", oid, "t"),
        (Reg::Class, "-", Oid::INVALID, "-"),
        (Reg::Class, "1259", Oid(1259), "pg_class"),
        (Reg::Class, "4000000", Oid(4_000_000), "4000000"),
        (Reg::Role, "\"Ann\"", Oid(20_000), "\"Ann\""),
        (Reg::Namespace, "pg_catalog", Oid(11), "pg_catalog"),
        (Reg::Proc, "now", f::F_NOW, "now"),
        (Reg::Oper, "||/", Oid(597), "||/"),
        (Reg::Oper, "0", Oid::INVALID, "0"),
        (Reg::Collation, "\"C\"", Oid(950), "\"C\""),
    ];
    for (kind, text, want, out) in cases {
        assert_eq!(read(s, kind, text, true).unwrap().unwrap(), want, "{text}");
        assert_eq!(write(s, kind, want).unwrap(), out, "{text}");
    }
    assert_eq!(write(s, Reg::Procedure, f::F_NOW).unwrap(), "now()");
    assert_eq!(write(s, Reg::Operator, Oid(597)).unwrap(), "||/(NONE,double precision)");
    assert_eq!(write(s, Reg::Type, pg_type::INT4OID).unwrap(), "integer");
    let errors = [
        (
            Reg::Class,
            "ng_catalog.x",
            states::UNDEFINED_TABLE,
            "relation \"ng_catalog.x\" does not exist",
        ),
        (Reg::Class, "a..b", states::INVALID_NAME, "invalid name syntax"),
        (Reg::Role, "nobody", states::UNDEFINED_OBJECT, "role \"nobody\" does not exist"),
        (Reg::Role, "a.b", states::INVALID_NAME, "invalid name syntax"),
        (Reg::Namespace, "nope", states::UNDEFINED_SCHEMA, "schema \"nope\" does not exist"),
        (Reg::Oper, "//", states::UNDEFINED_FUNCTION, "operator does not exist: //"),
        (Reg::Oper, "+", states::AMBIGUOUS_FUNCTION, "more than one operator named +"),
        (Reg::Proc, "know", states::UNDEFINED_FUNCTION, "function \"know\" does not exist"),
        (Reg::Proc, "abs", states::AMBIGUOUS_FUNCTION, "more than one function named \"abs\""),
        (Reg::Procedure, "now", states::INVALID_TEXT_REPRESENTATION, "expected a left parenthesis"),
        (
            Reg::Procedure,
            "now(",
            states::INVALID_TEXT_REPRESENTATION,
            "expected a right parenthesis",
        ),
        (Reg::Operator, "+()", states::TOO_MANY_ARGUMENTS, "too many arguments"),
        (
            Reg::Class,
            "99999999999",
            states::NUMERIC_VALUE_OUT_OF_RANGE,
            "value \"99999999999\" is out of range for type oid",
        ),
    ];
    for (kind, text, code, message) in errors {
        let error = read(s, kind, text, true).unwrap().unwrap_err();
        assert_eq!((error.code, &*error.message), (code, message), "{text}");
    }
    assert_eq!(read(s, Reg::Procedure, "now()", true).unwrap().unwrap(), f::F_NOW);
}

#[test]
fn a_schema_that_is_not_there_is_no_object_for_who_does_not_want_to_fail() {
    use regtypes::{Reg, read};
    let mut kit = kit();
    let s = &mut kit.session;
    crate::testing::names(s);
    let types = [
        (Reg::Type, "ng_catalog.int4"),
        (Reg::Type, "ng_catalog.int4[]"),
        (Reg::Procedure, "pg_catalog.abs(ng_catalog.int4)"),
        (Reg::Operator, "pg_catalog.+(ng_catalog.int4,int4)"),
    ];
    for (kind, text) in types {
        let error = read(s, kind, text, true).unwrap().unwrap_err();
        assert_eq!(error.code, states::UNDEFINED_OBJECT, "{text}");
        assert!(error.message.starts_with("type \"ng_catalog.int4"), "{}", error.message);
        let error = read(s, kind, text, false).unwrap_err();
        assert_eq!(error.code, states::UNDEFINED_SCHEMA, "{text}");
        assert_eq!(error.message, "schema \"ng_catalog\" does not exist");
    }
    // The others say the same in both cases.
    let others = [
        (Reg::Class, "ng_catalog.pg_class", "relation \"ng_catalog.pg_class\" does not exist"),
        (Reg::Proc, "ng_catalog.now", "function \"ng_catalog.now\" does not exist"),
        (Reg::Procedure, "ng_catalog.now()", "function \"ng_catalog.now()\" does not exist"),
        (Reg::Oper, "ng_catalog.+", "operator does not exist: ng_catalog.+"),
        (
            Reg::Operator,
            "ng_catalog.+(int4,int4)",
            "operator does not exist: ng_catalog.+(int4,int4)",
        ),
        (
            Reg::Collation,
            "ng_catalog.\"C\"",
            "collation \"ng_catalog.C\" for encoding \"UTF8\" does not exist",
        ),
    ];
    for (kind, text, said) in others {
        for soft in [true, false] {
            assert_eq!(read(s, kind, text, soft).unwrap().unwrap_err().message, said);
        }
    }
}
