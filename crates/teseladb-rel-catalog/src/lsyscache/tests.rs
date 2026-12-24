use super::*;
use crate::testing::{kit, kit_with};
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_am, pg_class, pg_type as t};
use teseladb_rel_core::{FnCall, PgFn};
use teseladb_rel_nodes::CompareType;

/// The modifiers of the texts of limited length are written without the four bytes of their header.
fn length(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let modifier = call.args[0].as_ref().unwrap().as_i32()?;
    let text = if modifier > 4 { format!("({})", modifier - 4) } else { String::new() };
    Ok(Some(text.as_str().into()))
}

#[test]
fn the_names_of_the_types_are_those_of_the_reference() {
    let functions: [(&'static str, PgFn); 2] =
        [("bpchartypmodout", length), ("varchartypmodout", length)];
    let mut kit = kit_with(&functions);
    let s = &mut kit.session;
    for line in include_str!("../../testdata/format_type.tsv").lines() {
        let [oid, modifier, with, without] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let oid = Oid(oid.parse().unwrap());
        let modifier: i32 = modifier.parse().unwrap();
        assert_eq!(format_type(s, oid, Some(modifier), false).unwrap(), with, "{line}");
        assert_eq!(format_type(s, oid, None, false).unwrap(), without, "{line}");
    }
    assert_eq!(format_type_be_qualified(s, t::OIDOID).unwrap(), "pg_catalog.oid");
    assert_eq!(format_type_extended(s, Oid(9_999_999), None, false).unwrap(), None);
    let error = format_type_be(s, Oid(9_999_999)).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for type 9999999");
}

#[test]
fn a_name_goes_between_quotes_when_it_has_to() {
    let mut kit = kit();
    let s = &mut kit.session;
    for line in include_str!("../../testdata/quoted.tsv").lines() {
        let (name, quoted) = line.split_once('\t').unwrap();
        assert_eq!(quote_identifier(s, name), quoted);
    }
    assert_eq!(quote_qualified_identifier(s, Some("A"), "b"), "\"A\".b");
    assert_eq!(quote_qualified_identifier(s, None, "select"), "\"select\"");
    s.guc.set("quote_all_identifiers", "on");
    assert_eq!(quote_identifier(s, "a"), "\"a\"");
}

#[test]
fn the_families_say_what_an_operator_means() {
    let mut kit = kit();
    let s = &mut kit.session;
    // int4 =, <, <> and int4 = int8.
    let (eq, lt, ne, eq48) = (Oid(96), Oid(97), Oid(518), Oid(15));
    let (btree, hash) = (Oid(1976), Oid(1977));
    assert_eq!(get_mergejoin_opfamilies(s, eq).unwrap(), [btree]);
    assert!(op_in_opfamily(s, eq48, btree).unwrap() && op_in_opfamily(s, eq48, hash).unwrap());
    assert_eq!(get_op_opfamily_strategy(s, lt, btree).unwrap(), 1);
    assert_eq!(get_op_opfamily_strategy(s, ne, btree).unwrap(), 0);
    assert_eq!(get_opfamily_member(s, btree, t::INT4OID, t::INT8OID, 3).unwrap(), eq48);
    assert_eq!(get_equality_op_for_ordering_op(s, lt).unwrap(), (eq, false));
    assert_eq!(get_equality_op_for_ordering_op(s, Oid(521)).unwrap(), (eq, true));
    assert_eq!(get_ordering_op_for_equality_op(s, eq, true).unwrap(), lt);
    // Hashes of the two sides of int4 = int8 are compared with int4 = int4 and int8 = int8.
    assert_eq!(get_compatible_hash_operators(s, eq48).unwrap(), Some((eq, Oid(410))));
    let hashes = get_op_hash_functions(s, eq48).unwrap();
    assert_eq!(hashes, Some((f::F_HASHINT4, f::F_HASHINT8)));
    assert_eq!(get_op_hash_functions(s, lt).unwrap(), None);
    assert!(equality_ops_are_compatible(s, eq, eq48).unwrap());
    assert!(!equality_ops_are_compatible(s, eq, Oid(98)).unwrap());
    assert!(comparison_ops_are_compatible(s, lt, eq48).unwrap());
    let read = get_op_index_interpretation(s, ne).unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!((get_commutator(s, lt).unwrap(), get_negator(s, lt).unwrap()), (Oid(521), Oid(525)));
    assert_eq!(op_input_types(s, eq48).unwrap(), (t::INT4OID, t::INT8OID));
    assert_eq!(get_opname(s, ne).unwrap().as_deref(), Some("<>"));
    assert!(op_strict(s, eq).unwrap());
    assert_eq!(op_volatile(s, eq).unwrap(), b'i');
    let array_eq = Oid(1070);
    assert!(op_hashjoinable(s, array_eq, t::INT4ARRAYOID).unwrap());
    assert!(!op_hashjoinable(s, array_eq, Oid(1561)).unwrap(), "an array of bit has no hash");
    assert!(op_mergejoinable(s, array_eq, Oid(1561)).unwrap());
    assert!(!op_mergejoinable(s, array_eq, Oid(1017)).unwrap(), "an array of point has no order");
}

#[test]
fn a_strategy_and_its_meaning_go_with_the_access_method() {
    let (btree, hash) = (pg_am::BTREE_AM_OID, pg_am::HASH_AM_OID);
    assert_eq!(index_am_translate_strategy(3, btree), CompareType::CompareEq);
    assert_eq!(index_am_translate_strategy(5, btree), CompareType::CompareGt);
    assert_eq!(index_am_translate_strategy(1, hash), CompareType::CompareEq);
}

#[test]
fn a_type_says_how_its_values_are_kept() {
    let mut kit = kit();
    let s = &mut kit.session;
    assert_eq!(get_typlenbyvalalign(s, t::INT8OID).unwrap(), (8, true, b'd'));
    assert_eq!(get_typlenbyvalalign(s, t::NAMEOID).unwrap(), (64, false, b'c'));
    assert_eq!(get_element_type(s, t::INT4ARRAYOID).unwrap(), t::INT4OID);
    // `name` has elements and is no array.
    assert_eq!(get_element_type(s, t::NAMEOID).unwrap(), Oid::INVALID);
    assert_eq!(get_array_type(s, t::INT4OID).unwrap(), t::INT4ARRAYOID);
    assert_eq!(get_promoted_array_type(s, t::INT4ARRAYOID).unwrap(), t::INT4ARRAYOID);
    assert_eq!(get_type_category_preferred(s, t::TEXTOID).unwrap(), (b'S', true));
    assert_eq!(get_typtype(s, t::RECORDOID).unwrap(), b'p');
    assert!(type_is_rowtype(s, t::RECORDOID).unwrap() && type_is_range(s, Oid(3904)).unwrap());
    assert!(type_is_multirange(s, Oid(4451)).unwrap() && !type_is_enum(s, t::INT4OID).unwrap());
    assert_eq!(get_range_subtype(s, Oid(3904)).unwrap(), t::INT4OID);
    assert_eq!(get_range_multirange(s, Oid(3904)).unwrap(), Oid(4451));
    assert_eq!(get_multirange_range(s, Oid(4451)).unwrap(), Oid(3904));
    assert_eq!(get_type_output_info(s, t::TEXTOID).unwrap(), (f::F_TEXTOUT, true));
    assert_eq!(get_type_input_info(s, t::INT4ARRAYOID).unwrap(), (f::F_ARRAY_IN, t::INT4OID));
    // numeric(10,2) keeps up to four groups of digits, and varchar(10) up to four bytes for each letter.
    assert_eq!(type_maximum_size(t::NUMERICOID, (10 << 16 | 2) + 4), 16);
    assert_eq!(type_maximum_size(t::VARCHAROID, 14), 44);
    assert_eq!(type_maximum_size(t::TEXTOID, -1), -1);
    assert_eq!(get_typavgwidth(s, t::TEXTOID, -1).unwrap(), 32);
    assert_eq!(get_typavgwidth(s, t::BPCHAROID, 14).unwrap(), 44);
    let error = get_type_input_info(s, Oid(9_999_999)).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for type 9999999");
}

#[test]
fn the_relations_and_their_columns_are_found() {
    let mut kit = kit();
    let s = &mut kit.session;
    let table = pg_class::RELATION_RELATION_ID;
    assert_eq!(get_relname_relid(s, "pg_class", Oid(11)).unwrap(), table);
    assert_eq!(get_relname_relid(s, "pg_class", Oid(2200)).unwrap(), Oid::INVALID);
    assert_eq!(get_attnum(s, table, "relname").unwrap(), 2);
    assert_eq!(get_attnum(s, table, "nothing").unwrap(), 0);
    assert_eq!(get_attname(s, table, 2, false).unwrap().as_deref(), Some("relname"));
    assert_eq!(get_attname(s, table, 99, true).unwrap(), None);
    let error = get_attname(s, table, 99, false).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for attribute 99 of relation 1259");
    assert_eq!(get_atttypetypmodcoll(s, table, 2).unwrap(), (t::NAMEOID, -1, Oid(950)));
    assert_eq!(get_rel_name(s, table).unwrap().as_deref(), Some("pg_class"));
    assert_eq!(
        (get_rel_relkind(s, table).unwrap(), get_rel_relkind(s, Oid(1)).unwrap()),
        (b'r', 0)
    );
    assert!(get_index_isvalid(s, Oid(2662)).unwrap());
    assert_eq!(get_index_column_opclass(s, Oid(2662), 1).unwrap(), Oid(1981));
}

#[test]
fn the_functions_and_the_casts_are_found() {
    let mut kit = kit();
    let s = &mut kit.session;
    assert_eq!(get_func_name(s, f::F_INT4PL).unwrap().as_deref(), Some("int4pl"));
    let ints = vec![t::INT4OID, t::INT4OID];
    assert_eq!(get_func_signature(s, f::F_INT4PL).unwrap(), (t::INT4OID, ints));
    assert!(func_strict(s, f::F_INT4PL).unwrap() && !get_func_retset(s, f::F_INT4PL).unwrap());
    assert_eq!(get_func_prokind(s, f::F_INT4PL).unwrap(), b'f');
    let error = get_func_rettype(s, Oid(9_999_999)).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for function 9999999");
    assert!(get_cast_oid(s, t::INT4OID, t::INT8OID, false).unwrap().is_valid());
    let error = get_cast_oid(s, t::INT4OID, t::POINTOID, false).unwrap_err();
    assert_eq!(error.message, "cast from type integer to type point does not exist");
    assert!(get_collation_isdeterministic(s, Oid(950)).unwrap());
}

#[test]
fn the_statistics_of_a_kind_are_read_from_their_row() {
    use crate::forms::PgStatistic;
    use teseladb_rel_core::array::Array;
    use teseladb_rel_core::relation::ElementLayout;
    let mut kit = kit();
    let s = &mut kit.session;
    let list = |element, values: Vec<Datum>| {
        let layout = ElementLayout::builtin(element).unwrap();
        let array = Array::vector(element, values.into_iter().map(Some).collect());
        Some(array.to_datum(layout).unwrap())
    };
    let row = PgStatistic {
        stakind2: 1,
        staop2: Oid(96),
        stacoll2: Oid(100),
        stavalues2: list(t::INT4OID, vec![7.into(), 9.into()]),
        stanumbers2: Some(vec![0.5, 0.25]),
        ..PgStatistic::default()
    };
    let row = row.row();
    let slot = get_attstatsslot(s, &row, 1, Oid::INVALID, (true, true)).unwrap().unwrap();
    assert_eq!((slot.staop, slot.stacoll, slot.valuetype), (Oid(96), Oid(100), t::INT4OID));
    assert_eq!((slot.values, slot.numbers), (vec![7.into(), 9.into()], vec![0.5, 0.25]));
    let empty = get_attstatsslot(s, &row, 1, Oid(96), (false, false)).unwrap().unwrap();
    assert!(empty.values.is_empty() && empty.numbers.is_empty());
    assert_eq!(get_attstatsslot(s, &row, 1, Oid(97), (true, true)).unwrap(), None);
    assert_eq!(get_attstatsslot(s, &row, 2, Oid::INVALID, (true, true)).unwrap(), None);
}
