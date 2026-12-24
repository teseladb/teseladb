//! What a function gives back, for functions of the catalogs and for declared ones. The types of the polymorphic ones are
//! those the reference gave with `pg_typeof`.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc as p, pg_type as t};
use teseladb_rel_core::result_type::{
    CallTypes, ResultClass, arguments, input_names, resolve_argument_types, result_name,
    result_type, type_class, type_columns,
};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, Oid, Session, SqlResult, TupleDesc, functions, states,
};
use teseladb_rel_testkit::{Kit, vector};

const DECLARED: Oid = Oid(90_000);

/// Declares a function whose arguments are these: mode, name and type.
fn declare(s: &mut Session, result: Oid, args: &[(u8, &str, Oid)]) {
    let input: Vec<Oid> =
        args.iter().filter(|a| !matches!(a.0, b'o' | b't')).map(|a| a.2).collect();
    let names: Vec<Datum> = args.iter().map(|a| a.1.into()).collect();
    let texts =
        teseladb_rel_core::array::Array::vector(t::TEXTOID, names.into_iter().map(Some).collect());
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(t::TEXTOID).unwrap();
    let row = s
        .need(CacheId::Procoid, &[functions::F_INT4PL.into()])
        .unwrap()
        .with(p::OID, Some(DECLARED.into()))
        .with(p::PRONAME, Some("declared".into()))
        .with(p::PRORETTYPE, Some(result.into()))
        .with(p::PRONARGS, Some((input.len() as i16).into()))
        .with(p::PROARGTYPES, Some(vector(t::OIDOID, &input)))
        .with(p::PROALLARGTYPES, {
            let all: Vec<Oid> = args.iter().map(|a| a.2).collect();
            Some(vector(t::OIDOID, &all))
        })
        .with(p::PROARGMODES, {
            let modes: Vec<u8> = args.iter().map(|a| a.0).collect();
            Some(vector(t::CHAROID, &modes))
        })
        .with(p::PROARGNAMES, Some(texts.to_datum(layout).unwrap()));
    s.catalog().insert(s, p::PROCEDURE_RELATION_ID, row).unwrap();
}

/// The names and the types of the columns of the declared function in a call with these arguments.
fn columns(s: &mut Session, args: &[Oid]) -> SqlResult<Vec<(String, u32)>> {
    let call = CallTypes { args, result: t::RECORDOID, collation: Oid::INVALID };
    let found = result_type(s, DECLARED, Some(call), None)?;
    assert_eq!(found.class, ResultClass::Composite);
    let desc = found.desc.unwrap();
    assert!(desc.type_mod >= 0, "a record says which one it is");
    Ok(desc.attributes.iter().map(|a| (a.name.to_string(), a.type_oid.0)).collect())
}

fn named(columns: &[(&str, Oid)]) -> Vec<(String, u32)> {
    columns.iter().map(|(name, oid)| ((*name).to_owned(), oid.0)).collect()
}

#[test]
fn the_functions_of_the_catalogs_have_their_results() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let scalar = result_type(s, functions::F_INT4PL, None, None).unwrap();
    assert_eq!((scalar.class, scalar.oid), (ResultClass::Scalar, t::INT4OID));
    let each = result_type(s, functions::F_JSON_EACH, None, None).unwrap();
    let found: Vec<_> =
        each.desc.unwrap().attributes.iter().map(|a| (a.name.to_string(), a.type_oid.0)).collect();
    assert_eq!(found, named(&[("key", t::TEXTOID), ("value", t::JSONOID)]));
    let void = type_class(s, t::VOIDOID).unwrap();
    assert_eq!(void, (ResultClass::Scalar, t::VOIDOID));
    assert_eq!(type_class(s, t::INTERNALOID).unwrap().0, ResultClass::Other);
    let missing = result_type(s, Oid(1), None, None).unwrap_err();
    assert_eq!(missing.message, "cache lookup failed for function 1");
}

#[test]
fn a_polymorphic_result_is_the_one_of_the_call() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let abs = functions::F_ARRAY_APPEND;
    let args = [t::INT4ARRAYOID, t::INT4OID];
    let call = CallTypes { args: &args, result: t::INT4ARRAYOID, collation: Oid::INVALID };
    assert_eq!(result_type(s, abs, Some(call), None).unwrap().oid, t::INT4ARRAYOID);
    let error = result_type(s, abs, None, None).unwrap_err();
    assert_eq!(error.code, states::DATATYPE_MISMATCH);
    assert_eq!(
        error.message,
        "could not determine actual result type for function \"array_append\" declared to return type anycompatiblearray"
    );
}

#[test]
fn polymorphic_columns_come_from_the_arguments() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    declare(
        s,
        t::RECORDOID,
        &[(b'i', "", t::ANYELEMENTOID), (b'o', "a", t::ANYELEMENTOID), (b'o', "", t::ANYARRAYOID)],
    );
    let found = columns(s, &[t::INT4OID]).unwrap();
    assert_eq!(found, named(&[("a", t::INT4OID), ("column2", t::INT4ARRAYOID)]));
    // Without the call the columns are not known.
    let without = result_type(s, DECLARED, None, None).unwrap();
    assert_eq!((without.class, without.desc.is_none()), (ResultClass::Record, true));
    let error = columns(s, &[t::INT4ARRAYOID]).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_OBJECT);
    assert!(error.message.starts_with("could not find array type for data type "));
}

#[test]
fn ranges_give_their_elements_and_their_multiranges() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    declare(
        s,
        t::RECORDOID,
        &[
            (b'i', "", t::ANYRANGEOID),
            (b'o', "a", t::ANYELEMENTOID),
            (b'o', "b", t::ANYARRAYOID),
            (b'o', "c", t::ANYMULTIRANGEOID),
        ],
    );
    let found = columns(s, &[t::INT4RANGEOID]).unwrap();
    let expected = named(&[("a", t::INT4OID), ("b", t::INT4ARRAYOID), ("c", t::INT4MULTIRANGEOID)]);
    assert_eq!(found, expected);
    let error = columns(s, &[t::INT4OID]).unwrap_err();
    assert_eq!(error.message, "argument declared anyrange is not a range type but type int4");
}

#[test]
fn multiranges_give_their_range_and_its_elements() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    declare(
        s,
        t::RECORDOID,
        &[
            (b'i', "", t::ANYMULTIRANGEOID),
            (b'o', "a", t::ANYELEMENTOID),
            (b'o', "b", t::ANYRANGEOID),
        ],
    );
    let found = columns(s, &[t::NUMMULTIRANGEOID]).unwrap();
    assert_eq!(found, named(&[("a", t::NUMERICOID), ("b", t::NUMRANGEOID)]));
    let error = columns(s, &[t::TEXTOID]).unwrap_err();
    assert_eq!(
        error.message,
        "argument declared anymultirange is not a multirange type but type text"
    );
}

#[test]
fn the_two_families_are_apart_and_take_the_collation_of_the_call() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    declare(
        s,
        t::RECORDOID,
        &[
            (b'i', "", t::ANYCOMPATIBLEARRAYOID),
            (b'i', "", t::ANYELEMENTOID),
            (b'o', "a", t::ANYCOMPATIBLEOID),
            (b'o', "b", t::ANYELEMENTOID),
        ],
    );
    let args = [t::TEXTARRAYOID, t::INT4OID];
    assert_eq!(columns(s, &args).unwrap(), named(&[("a", t::TEXTOID), ("b", t::INT4OID)]));
    let call = CallTypes { args: &args, result: t::RECORDOID, collation: Oid(950) };
    let desc = result_type(s, DECLARED, Some(call), None).unwrap().desc.unwrap();
    let collations: Vec<Oid> = desc.attributes.iter().map(|a| a.collation).collect();
    assert_eq!(collations, [Oid(950), Oid::INVALID]);
}

#[test]
fn a_record_has_the_columns_the_statement_asks_for() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let populate = functions::F_JSON_TO_RECORD;
    assert_eq!(result_type(s, populate, None, None).unwrap().class, ResultClass::Record);
    let wanted = Rc::new(TupleDesc::new(vec![Attribute::new("x", t::INT4OID, -1, Oid::INVALID)]));
    let found = result_type(s, populate, None, Some(&wanted)).unwrap();
    assert_eq!(found.class, ResultClass::Composite);
    assert!(Rc::ptr_eq(&found.desc.unwrap(), &wanted));
}

#[test]
fn one_argument_given_back_is_a_scalar_with_a_name() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    declare(
        s,
        t::INT4OID,
        &[(b'i', "x", t::INT4OID), (b'i', "", t::INT4OID), (b'o', "y", t::INT4OID)],
    );
    assert_eq!(result_type(s, DECLARED, None, None).unwrap().class, ResultClass::Scalar);
    assert_eq!(result_name(s, DECLARED).unwrap().as_deref(), Some("y"));
    let row = s.need(CacheId::Procoid, &[DECLARED.into()]).unwrap();
    assert_eq!(input_names(&row).unwrap(), [Some("x".to_owned()), None]);
    let found = arguments(&row).unwrap();
    assert_eq!(found.modes.as_deref(), Some(&b"iio"[..]));
    assert_eq!(found.types.len(), 3);
}

#[test]
fn the_arguments_of_a_body_take_the_types_of_the_call() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let mut types = [t::ANYARRAYOID, t::ANYELEMENTOID, t::TEXTOID, t::ANYARRAYOID];
    let given = [t::INT4ARRAYOID, t::TEXTOID];
    assert!(resolve_argument_types(s, &mut types, Some(b"ioio"), &given).unwrap());
    assert_eq!(types, [t::INT4ARRAYOID, t::INT4OID, t::TEXTOID, t::INT4ARRAYOID]);
    let mut types = [t::ANYELEMENTOID];
    assert!(!resolve_argument_types(s, &mut types, None, &[Oid::INVALID]).unwrap());
}

#[test]
fn the_columns_of_a_type_can_have_other_names() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let one = type_columns(s, t::INT4OID, &["n"]).unwrap();
    assert_eq!((&*one.attributes[0].name, one.len()), ("n", 1));
    let mut message = |oid, names: &[&str]| type_columns(s, oid, names).unwrap_err().message;
    assert_eq!(message(t::INT4OID, &[]), "no column alias was provided");
    assert_eq!(
        message(t::INT4OID, &["a", "b"]),
        "number of aliases does not match number of columns"
    );
    assert_eq!(
        message(t::RECORDOID, &["a"]),
        "could not determine row description for function returning record"
    );
    assert_eq!(message(t::INTERNALOID, &[]), "function in FROM has unsupported return type");
}
