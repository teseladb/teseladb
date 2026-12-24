use teseladb_rel_core::ids::{pg_attribute, pg_enum, pg_type as t};
use teseladb_rel_core::record::{deform, form, row_type};
use teseladb_rel_core::{Datum, FnCall, FnInfo, FnState, Oid, Row, functions as f};
use teseladb_rel_nodes::{Node, pipeline::Pipeline};

use crate::testing::eval::check_cases;
use crate::testing::{Test, Value, describe};

#[test]
fn the_answers_of_the_reference_are_given() {
    check_cases(&mut Test::new(), include_str!("cases/answers.txt"));
}

/// A composite type with a column dropped between two.
fn complex(test: &mut Test) -> Oid {
    let columns = [("r", t::INT4OID, -1), ("gone", t::INT4OID, -1), ("i", t::TEXTOID, -1)];
    let (oid, table) = test.composite("complex", &columns);
    test.change_attribute(table, 2, pg_attribute::ATTISDROPPED, true.into());
    oid
}

#[test]
fn a_named_row_is_read_and_written() {
    let test = &mut Test::new();
    let oid = complex(test);
    for (text, wanted) in [
        ("(1,a)", "(1,a)"),
        (" ( 1,\" b\"\"c\" ) ", "(1,\" b\"\"c \")"),
        ("(,)", "(,)"),
        ("(,\"\")", "(,\"\")"),
        ("(,\\,)", "(,\",\")"),
        ("1,a)", "malformed record literal: \"1,a)\" DETAIL: Missing left parenthesis."),
        ("(1)", "malformed record literal: \"(1)\" DETAIL: Too few columns."),
        ("(1,2,3)", "malformed record literal: \"(1,2,3)\" DETAIL: Too many columns."),
        ("(1,a", "malformed record literal: \"(1,a\" DETAIL: Unexpected end of input."),
        ("(1,a)x", "malformed record literal: \"(1,a)x\" DETAIL: Junk after right parenthesis."),
        ("(x,a)", "invalid input syntax for type integer: \"x\""),
    ] {
        let given = match test.read(oid, text) {
            Ok(value) => test.show(oid, &Some(value)),
            Err(e) => describe(e),
        };
        assert_eq!(given, wanted);
    }
    for text in ["(1,a)", "(,)"] {
        assert_eq!(test.through_binary(oid, text), text);
    }
    assert_eq!(test.val(oid, "(1,a)").map(|v| deform(test.s(), &v).unwrap().1.0.len()), Some(3));
}

#[test]
fn a_broken_message_is_an_error() {
    let test = &mut Test::new();
    let oid = complex(test);
    let mut receive = |numbers: &[i32]| {
        let bytes: Vec<u8> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
        let args = [Some(bytes.into()), Some(oid.into()), Some((-1).into())];
        let types = [t::INTERNALOID, t::OIDOID, t::INT4OID];
        describe(test.call(f::F_RECORD_RECV, &types, &args).unwrap_err())
    };
    assert_eq!(receive(&[3]), "wrong number of columns: 3, expected 2");
    assert_eq!(
        receive(&[2, 25]),
        "binary data has type 25 (text) instead of expected 23 (integer) in record column 1"
    );
    assert_eq!(receive(&[2, 23, 9]), "insufficient data left in message");
}

#[test]
fn rows_with_columns_dropped_are_compared_without_them() {
    let test = &mut Test::new();
    let oid = complex(test);
    let named = test.val(oid, "(1,a)");
    let plain = test.run("select row(1, 'a')::record;");
    assert_eq!(plain.unwrap(), ["(1,a)"]);
    let desc = row_type(test.s(), oid, -1).unwrap();
    let live = desc.attributes.iter().filter(|a| !a.dropped).cloned().collect();
    let desc = teseladb_rel_core::row::TupleDesc::new(live);
    let row = Row(vec![Some(1.into()), Some("a".into())]);
    let other = super::row::anonymous(test.s(), &desc, row).unwrap();
    let args = [named, Some(other)];
    let types = [t::RECORDOID; 2];
    assert_eq!(test.call(f::F_RECORD_EQ, &types, &args), Ok(Some(true.into())));
    let hashes = args.map(|a| test.call(f::F_HASH_RECORD, &types[..1], &[a]).unwrap());
    assert_eq!(hashes[0], hashes[1]);
}

/// A type with some values, each with its identifier and its place.
fn colours(test: &mut Test, values: &[(u32, f32, &str)]) -> Oid {
    let oid = test.add_type(
        t::OIDOID,
        &[
            (t::TYPNAME, "colour".into()),
            (t::TYPTYPE, t::TYPTYPE_ENUM.into()),
            (t::TYPINPUT, f::F_ENUM_IN.into()),
            (t::TYPOUTPUT, f::F_ENUM_OUT.into()),
            (t::TYPRECEIVE, f::F_ENUM_RECV.into()),
            (t::TYPSEND, f::F_ENUM_SEND.into()),
        ],
    );
    let array =
        test.add_type(t::OIDARRAYOID, &[(t::TYPNAME, "_colour".into()), (t::TYPELEM, oid.into())]);
    let s = test.s();
    let row = (*s.type_info(oid).unwrap().row).clone().with(t::TYPARRAY, Some(array.into()));
    s.catalog().update(s, t::TYPE_RELATION_ID, row).unwrap();
    for (value, place, label) in values {
        let row = Row(vec![None; pg_enum::NATTS_PG_ENUM as usize])
            .with(pg_enum::OID, Some(Oid(*value).into()))
            .with(pg_enum::ENUMTYPID, Some(oid.into()))
            .with(pg_enum::ENUMSORTORDER, Some((*place).into()))
            .with(pg_enum::ENUMLABEL, Some((*label).into()));
        s.catalog().insert(s, pg_enum::ENUM_RELATION_ID, row).unwrap();
    }
    oid
}

const COLOURS: &[(u32, f32, &str)] =
    &[(70000, 1.0, "red"), (70002, 2.0, "green"), (70005, 1.5, "orange"), (70004, 3.0, "blue")];

#[test]
fn the_values_of_an_enumerated_type_go_in_their_order() {
    let test = &mut Test::new();
    let oid = colours(test, COLOURS);
    let array = test.s().type_info(oid).unwrap().array;
    assert_eq!(test.val(oid, "green"), Some(Oid(70002).into()));
    assert_eq!(test.through_binary(oid, "orange"), "orange");
    assert_eq!(
        describe(test.read(oid, "pink").unwrap_err()),
        "invalid input value for enum colour: \"pink\""
    );
    let mut ask = |function, a, b, result| test.f(function, &[(oid, a), (oid, b)], result);
    assert_eq!(ask(f::F_ENUM_LT, "red", "green", t::BOOLOID), "t");
    assert_eq!(ask(f::F_ENUM_LT, "orange", "green", t::BOOLOID), "t");
    assert_eq!(ask(f::F_ENUM_CMP, "blue", "orange", t::INT4OID), "1");
    assert_eq!(ask(f::F_ENUM_SMALLER, "blue", "orange", oid), "orange");
    assert_eq!(ask(f::F_ENUM_LARGER, "blue", "orange", oid), "blue");
    assert_eq!(ask(f::F_ENUM_FIRST, "NULL", "NULL", oid), "red");
    assert_eq!(ask(f::F_ENUM_LAST, "NULL", "NULL", oid), "blue");
    let bounds = f::F_ENUM_RANGE_ANYENUM_ANYENUM;
    assert_eq!(ask(bounds, "orange", "green", array), "{orange,green}");
    assert_eq!(ask(bounds, "NULL", "orange", array), "{red,orange}");
    assert_eq!(ask(bounds, "green", "NULL", array), "{green,blue}");
    assert_eq!(ask(bounds, "blue", "red", array), "{}");
    let all = test.f(f::F_ENUM_RANGE_ANYENUM, &[(oid, "NULL")], array);
    assert_eq!(all, "{red,orange,green,blue}");
}

#[test]
fn a_type_without_values_has_no_first_one() {
    let test = &mut Test::new();
    let oid = colours(test, &[]);
    let e = test.try_f(f::F_ENUM_FIRST, &[(oid, "NULL")]).unwrap_err();
    assert_eq!(e.message, "enum colour contains no values");
}

#[test]
fn a_value_is_not_used_before_it_commits() {
    let test = &mut Test::new();
    let oid = colours(test, COLOURS);
    teseladb_rel_core::enums::add_uncommitted(test.s(), Oid(70004)).unwrap();
    let wanted = "unsafe use of new value \"blue\" of enum type colour \
                  HINT: New enum values must be committed before they can be used.";
    assert_eq!(describe(test.read(oid, "blue").unwrap_err()), wanted);
    assert_eq!(describe(test.try_f(f::F_ENUM_LAST, &[(oid, "NULL")]).unwrap_err()), wanted);
    assert!(test.read(oid, "red").is_ok());
}

#[test]
fn the_evaluator_tests_the_values_of_a_domain() {
    let test = &mut Test::new();
    let domain = test.add_type(
        t::INT4OID,
        &[
            (t::TYPNAME, "positive".into()),
            (t::TYPTYPE, t::TYPTYPE_DOMAIN.into()),
            (t::TYPBASETYPE, t::INT4OID.into()),
            (t::TYPINPUT, f::F_DOMAIN_IN.into()),
            (t::TYPRECEIVE, f::F_DOMAIN_RECV.into()),
        ],
    );
    test.s().slot::<Pipeline>().evaluate = |_, node, _| {
        use teseladb_rel_core::{SqlError, states};
        let Node::CoerceToDomain(n) = node else { panic!("{node:?}") };
        let Some(Node::Const(c)) = &n.arg else { panic!("{node:?}") };
        match &c.constvalue {
            None => Err(SqlError::new(states::NOT_NULL_VIOLATION, "null")),
            Some(Datum::Int4(n)) if *n < 1 => Err(SqlError::new(states::CHECK_VIOLATION, "check")),
            Some(Datum::Int4(13)) => Err(SqlError::new(states::DIVISION_BY_ZERO, "other")),
            value => Ok(value.clone()),
        }
    };
    let ask =
        |test: &mut Test, text: Option<&str>, soft: bool| -> (Result<Value, String>, String) {
            let info = test.s().function(f::F_DOMAIN_IN).unwrap();
            let info = FnInfo { ..(*info).clone() };
            let mut state = FnState { soft_error: soft.then_some(None), ..FnState::default() };
            let value = test.kit.session.invoke(&mut FnCall {
                args: &[text.map(Datum::text), Some(domain.into()), Some((-1).into())],
                collation: Oid::INVALID,
                info: &info,
                state: &mut state,
            });
            let kept = state.soft_error.flatten().map(|e| e.message).unwrap_or_default();
            (value.map_err(|e| e.message), kept)
        };
    let hard = |m: &str| (Err(m.to_owned()), String::new());
    assert_eq!(ask(test, Some("7"), false), (Ok(Some(7.into())), String::new()));
    assert_eq!(ask(test, Some("0"), false), hard("check"));
    assert_eq!(ask(test, None, false), hard("null"));
    assert_eq!(ask(test, Some("0"), true), (Ok(None), "check".into()));
    assert_eq!(ask(test, Some("x"), true).1, "invalid input syntax for type integer: \"x\"");
    assert_eq!(ask(test, Some("13"), true), hard("other"));
    let args = [Some(vec![0, 0, 0, 9].into()), Some(domain.into()), Some((-1).into())];
    let types = [t::INTERNALOID, t::OIDOID, t::INT4OID];
    assert_eq!(test.call(f::F_DOMAIN_RECV, &types, &args), Ok(Some(9.into())));
}

#[test]
fn a_row_is_formed_of_its_type() {
    let test = &mut Test::new();
    let oid = complex(test);
    let desc = row_type(test.s(), oid, -1).unwrap();
    let row = Row(vec![Some(4.into()), None, Some("z".into())]);
    let value = form(test.s(), &desc, row).unwrap();
    assert_eq!(test.show(oid, &Some(value)), "(4,z)");
}
