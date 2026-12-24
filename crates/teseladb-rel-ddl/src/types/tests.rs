use teseladb_rel_catalog::dependency::{Deletion, drop_object, rows_of};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{functions, states};

use super::*;
use crate::testing::kit;

fn form(s: &Session, name: &str) -> PgType {
    PgType {
        typname: name.to_owned(),
        typnamespace: PG_PUBLIC_NAMESPACE,
        typowner: s.user,
        typlen: -1,
        typtype: t::TYPTYPE_BASE,
        typcategory: t::TYPCATEGORY_USER,
        typdelim: b',',
        typinput: functions::F_TEXTIN,
        typoutput: functions::F_TEXTOUT,
        typalign: t::TYPALIGN_INT,
        typstorage: t::TYPSTORAGE_EXTENDED,
        typtypmod: -1,
        ..PgType::default()
    }
}

fn make(s: &mut Session, form: PgType) -> SqlResult<Oid> {
    let oid = create_type(s, NewType { form, ..NewType::default() })?;
    increment(s)?;
    Ok(oid)
}

#[test]
fn a_type_that_was_declared_keeps_its_identifier_when_it_is_defined() {
    let mut kit = kit();
    let s = &mut kit.session;
    let user = s.user;
    let shell = create_shell(s, "money2", PG_PUBLIC_NAMESPACE, user).unwrap();
    increment(s).unwrap();
    assert!(!type_row(s, shell).unwrap().typisdefined);
    let of = form(s, "money2");
    assert_eq!(make(s, of).unwrap(), shell);
    assert!(type_row(s, shell).unwrap().typisdefined);
    let own = ObjectAddress::new(PgType::CATALOG, shell);
    let on: Vec<_> = rows_of(s, own).unwrap().iter().map(|r| r.refobjid).collect();
    assert_eq!(on, [PG_PUBLIC_NAMESPACE]);
    let of = form(s, "money2");
    let error = make(s, of).unwrap_err();
    assert_eq!(error.code, states::DUPLICATE_OBJECT);
    assert_eq!(error.message, "type \"money2\" already exists");
    drop_object(s, own, Deletion::default()).unwrap();
    increment(s).unwrap();
    assert!(type_row(s, shell).is_err());
}

#[test]
fn the_size_the_alignment_and_the_storage_agree() {
    let mut kit = kit();
    let s = &mut kit.session;
    let base = form(s, "x");
    let mut fails = |form: PgType| make(s, form).unwrap_err().message.clone();
    assert_eq!(fails(PgType { typlen: -3, ..base.clone() }), "invalid type internal size -3");
    let by_value = PgType { typbyval: true, typlen: 4, ..base.clone() };
    assert_eq!(
        fails(PgType { typalign: b'd', ..by_value.clone() }),
        "alignment \"d\" is invalid for passed-by-value type of size 4"
    );
    assert_eq!(
        fails(PgType { typlen: 3, ..by_value.clone() }),
        "internal size 3 is invalid for passed-by-value type"
    );
    assert_eq!(fails(by_value), "fixed-size types must have storage PLAIN");
    assert_eq!(
        fails(PgType { typalign: b'c', ..base }),
        "alignment \"c\" is invalid for variable-length type"
    );
}

#[test]
fn the_array_follows_the_name_of_its_type() {
    let mut kit = kit();
    let s = &mut kit.session;
    let of = form(s, "one");
    let array = crate::rows::new_oid::<PgType>(s).unwrap();
    let one = make(s, PgType { typarray: array, ..of }).unwrap();
    finish_array(s, array, one, "one");
    rename_type(s, one, "two").unwrap();
    increment(s).unwrap();
    assert_eq!(type_row(s, array).unwrap().typname, "_two");
    // The name of an array the server gave is not in the way.
    rename_type(s, one, "_two").unwrap();
    increment(s).unwrap();
    assert_eq!(type_row(s, one).unwrap().typname, "_two");
    assert_eq!(type_row(s, array).unwrap().typname, "__two");
    let of = form(s, "three");
    make(s, of).unwrap();
    let error = rename_type(s, one, "three").unwrap_err();
    assert_eq!(error.message, "type \"three\" already exists");
}

fn finish_array(s: &mut Session, array: Oid, element: Oid, name: &str) {
    let of = PgType {
        oid: array,
        typname: array_name(s, name, PG_PUBLIC_NAMESPACE).unwrap(),
        typelem: element,
        typcategory: t::TYPCATEGORY_ARRAY,
        typsubscript: functions::F_ARRAY_SUBSCRIPT_HANDLER,
        ..form(s, "")
    };
    create_type(s, NewType { form: of, implicit_array: true, relation_kind: 0 }).unwrap();
    increment(s).unwrap();
}

#[test]
fn a_multirange_is_named_after_its_range() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut name = |of: &str| multirange_name(s, of, PG_PUBLIC_NAMESPACE).unwrap();
    assert_eq!(name("floatrange"), "floatmultirange");
    assert_eq!(name("spans"), "spans_multirange");
    let of = form(s, "amultirange");
    make(s, of).unwrap();
    let error = multirange_name(s, "arange", PG_PUBLIC_NAMESPACE).unwrap_err();
    assert_eq!(error.message, "type \"amultirange\" already exists");
    assert_eq!(
        error.fields.detail.as_deref(),
        Some("Failed while creating a multirange type for type \"arange\".")
    );
}

#[test]
fn types_are_made_and_changed_as_in_the_reference() {
    crate::testing::script::check(&mut kit(), include_str!("../testing/data/types.out"));
}

#[test]
fn domains_are_made_and_changed_as_in_the_reference() {
    crate::testing::script::check(&mut kit(), include_str!("../testing/data/domain.out"));
}

#[test]
fn the_types_of_ranges_are_those_of_the_reference() {
    crate::testing::script::check(&mut kit(), include_str!("../testing/data/range.out"));
}
