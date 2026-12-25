use super::*;
use crate::forms::{PgConstraint, PgEnum};
use crate::known;
use crate::testing::kit;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_am, pg_class, pg_constraint, pg_type as t};
use teseladb_rel_nodes::{Const, Node, to_text};

#[test]
fn the_default_classes_are_those_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    let methods = s.catalog().scan(s, pg_am::ACCESS_METHOD_RELATION_ID, &[]).unwrap();
    let methods: Vec<(Oid, String)> = methods
        .iter()
        .map(|r| (r.oid(pg_am::OID).unwrap(), r.str(pg_am::AMNAME).unwrap().to_owned()))
        .collect();
    for line in include_str!("../../testdata/defaults.tsv").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let type_oid = Oid(fields[0].parse().unwrap());
        for pair in fields[3].split(' ') {
            let (method, class) = pair.split_once('=').unwrap();
            let method = methods.iter().find(|m| m.1 == method).unwrap().0;
            let found = default_opclass(s, type_oid, method).unwrap();
            let row = s.need(CacheId::Claoid, &[found.into()]).unwrap();
            assert_eq!(PgOpclass::of(&row).unwrap().opcname, class, "{line}");
        }
    }
    // A type that is another one in memory uses the class of that one, and arrays that of all of them.
    let of = |s: &mut Session, type_oid| {
        let class = default_opclass(s, type_oid, pg_am::BTREE_AM_OID).unwrap();
        s.lookup(CacheId::Claoid, &[class.into()])
            .unwrap()
            .map(|r| PgOpclass::of(&r).unwrap().opcname)
    };
    assert_eq!(of(s, t::VARCHAROID).as_deref(), Some("text_ops"));
    assert_eq!(of(s, t::INT4ARRAYOID).as_deref(), Some("array_ops"));
    assert_eq!(of(s, t::POINTOID), None);
}

#[test]
fn what_a_type_can_do_is_what_its_classes_say() {
    let mut kit = kit();
    let s = &mut kit.session;
    for line in include_str!("../../testdata/operations.tsv").lines() {
        let v: Vec<Oid> = line.split('\t').map(|n| Oid(n.parse().unwrap())).collect();
        let e = lookup(s, v[0]).unwrap();
        let found = [e.lt_opr, e.eq_opr, e.gt_opr, e.cmp_proc, e.hash_proc, e.hash_extended_proc];
        assert_eq!(found, v[1..], "{line}");
    }
}

#[test]
fn a_container_of_anything_does_what_does_not_need_its_contents() {
    let mut kit = kit();
    let s = &mut kit.session;
    let array = lookup(s, t::ANYARRAYOID).unwrap();
    let found = [array.eq_opr, array.lt_opr, array.gt_opr, array.cmp_proc, array.hash_proc];
    assert_eq!(found, [Oid::INVALID; 5]);
    for type_oid in [t::ANYRANGEOID, t::ANYMULTIRANGEOID, t::RECORDOID] {
        let e = lookup(s, type_oid).unwrap();
        assert!(e.eq_opr.is_valid() && e.lt_opr.is_valid() && e.cmp_proc.is_valid());
        assert_eq!([e.hash_proc, e.hash_extended_proc], [Oid::INVALID; 2]);
    }
}

#[test]
fn a_container_does_what_its_contents_can() {
    let mut kit = kit();
    let s = &mut kit.session;
    let ints = lookup(s, t::INT4ARRAYOID).unwrap();
    assert_eq!((ints.eq_opr, ints.cmp_proc), (known::ARRAY_EQ_OP, f::F_BTARRAYCMP));
    assert_eq!((ints.hash_proc, ints.lt_opr), (f::F_HASH_ARRAY, known::ARRAY_LT_OP));
    // There is order and no hash for bit.
    let bits = lookup(s, Oid(1561)).unwrap();
    assert_eq!((bits.eq_opr, bits.hash_proc), (known::ARRAY_EQ_OP, Oid::INVALID));
    let points = lookup(s, Oid(1017)).unwrap();
    assert_eq!((points.eq_opr, points.cmp_proc), (Oid::INVALID, Oid::INVALID));
    let range = lookup(s, Oid(3904)).unwrap();
    assert_eq!(range.hash_proc, f::F_HASH_RANGE);
    // A row whose columns have all of it, and one with a column of privileges, which has no order.
    let am = s.need(CacheId::Reloid, &[pg_am::ACCESS_METHOD_RELATION_ID.into()]).unwrap();
    let am = lookup(s, am.oid(pg_class::RELTYPE).unwrap()).unwrap();
    assert_eq!((am.eq_opr, am.cmp_proc), (known::RECORD_EQ_OP, f::F_BTRECORDCMP));
    let class = s.need(CacheId::Reloid, &[pg_class::RELATION_RELATION_ID.into()]).unwrap();
    let class = lookup(s, class.oid(pg_class::RELTYPE).unwrap()).unwrap();
    assert_eq!(class.cmp_proc, Oid::INVALID);
}

#[test]
fn some_types_are_the_same_in_memory() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut can = |a, b| is_binary_coercible(s, a, b).unwrap();
    assert!(can(t::VARCHAROID, t::TEXTOID) && can(t::INT4OID, t::INT4OID));
    assert!(can(t::INT4OID, t::OIDOID) && !can(t::INT4OID, t::INT8OID));
    assert!(can(t::INT4ARRAYOID, t::ANYARRAYOID) && !can(t::INT4OID, t::ANYARRAYOID));
    assert!(can(t::INT4OID, t::ANYNONARRAYOID) && can(t::INT4OID, t::ANYELEMENTOID));
    assert!(can(Oid(3904), t::ANYRANGEOID) && can(Oid(4451), t::ANYMULTIRANGEOID));
    // It is so only in an assignment or when it is written.
    assert!(!can(t::OIDOID, t::INT4OID) && !can(t::TEXTOID, t::XMLOID));
}

#[test]
fn a_range_says_how_its_bounds_are_compared() {
    let mut kit = kit();
    let s = &mut kit.session;
    let range = range_info(s, Oid(3904)).unwrap();
    assert_eq!((range.subtype, range.collation), (t::INT4OID, Oid::INVALID));
    assert_eq!((range.compare, range.canonical), (f::F_BTINT4CMP, f::F_INT4RANGE_CANONICAL));
    assert_eq!(multirange_info(s, Oid(4451)).unwrap().0, Oid(3904));
    let error = range_info(s, t::INT4OID).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for range type 23");
}

#[test]
fn a_domain_brings_the_conditions_of_the_ones_under_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    let catalog = s.catalog();
    let domain = |oid, base, not_null| PgType {
        oid: Oid(oid),
        typname: format!("d{oid}"),
        typnamespace: Oid(2200),
        typlen: 4,
        typtype: t::TYPTYPE_DOMAIN,
        typbasetype: base,
        typnotnull: not_null,
        typtypmod: -1,
        ..PgType::default()
    };
    for row in [domain(20000, t::INT4OID, true), domain(20001, Oid(20000), false)] {
        catalog.insert(s, PgType::CATALOG, row.row()).unwrap();
    }
    let tree = to_text(&Node::from(Const { consttype: t::BOOLOID, ..Const::default() }));
    for (oid, of, name) in [(1, 20001, "b"), (2, 20001, "a"), (3, 20000, "z")] {
        let row = PgConstraint {
            oid: Oid(21000 + oid),
            conname: name.to_owned(),
            connamespace: Oid(2200),
            contype: pg_constraint::CONSTRAINT_CHECK,
            contypid: Oid(of),
            conbin: Some(tree.clone()),
            ..PgConstraint::default()
        };
        catalog.insert(s, PgConstraint::CATALOG, row.row()).unwrap();
    }
    crate::increment(s).unwrap();
    let found = domain_constraints(s, Oid(20001)).unwrap();
    let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["NOT NULL", "z", "a", "b"]);
    assert!(found[0].check.is_none() && found[1].check.is_some());
    assert_eq!(get_base_type(s, Oid(20001)).unwrap(), t::INT4OID);
    assert!(is_binary_coercible(s, Oid(20001), t::INT4OID).unwrap());
}

#[test]
fn a_domain_over_a_range_has_order_and_no_hash() {
    let mut kit = kit();
    let s = &mut kit.session;
    let catalog = s.catalog();
    for (oid, base) in [(20000, Oid(3904)), (20001, Oid(4451))] {
        let row = PgType {
            oid: Oid(oid),
            typname: format!("d{oid}"),
            typnamespace: Oid(2200),
            typlen: -1,
            typtype: t::TYPTYPE_DOMAIN,
            typisdefined: true,
            typbasetype: base,
            typtypmod: -1,
            ..PgType::default()
        };
        catalog.insert(s, PgType::CATALOG, row.row()).unwrap();
    }
    crate::increment(s).unwrap();
    for (domain, base) in [(Oid(20000), Oid(3904)), (Oid(20001), Oid(4451))] {
        let (domain, base) = (lookup(s, domain).unwrap(), lookup(s, base).unwrap());
        assert!(base.eq_opr.is_valid() && base.lt_opr.is_valid() && base.hash_proc.is_valid());
        assert_eq!(
            (domain.eq_opr, domain.lt_opr, domain.gt_opr, domain.cmp_proc),
            (base.eq_opr, base.lt_opr, base.gt_opr, base.cmp_proc)
        );
        assert_eq!([domain.hash_proc, domain.hash_extended_proc], [Oid::INVALID; 2]);
    }
}

#[test]
fn the_values_of_an_enumeration_come_in_their_order() {
    let mut kit = kit();
    let s = &mut kit.session;
    for (n, order, label) in [(1, 2.0, "last"), (2, 1.0, "first"), (3, 1.5, "between")] {
        let row = PgEnum {
            oid: Oid(22000 + n),
            enumtypid: Oid(20002),
            enumsortorder: order,
            enumlabel: label.to_owned(),
        };
        s.catalog().insert(s, PgEnum::CATALOG, row.row()).unwrap();
    }
    crate::increment(s).unwrap();
    let labels = enum_labels(s, Oid(20002)).unwrap();
    let labels: Vec<&str> = labels.iter().map(|l| l.enumlabel.as_str()).collect();
    assert_eq!(labels, ["first", "between", "last"]);
}

#[test]
fn the_columns_of_a_row_are_those_of_its_relation() {
    let mut kit = kit();
    let s = &mut kit.session;
    let am = s.need(CacheId::Reloid, &[pg_am::ACCESS_METHOD_RELATION_ID.into()]).unwrap();
    let desc = rowtype_desc(s, am.oid(pg_class::RELTYPE).unwrap(), -1).unwrap();
    assert_eq!(desc.attributes.len(), 4);
    let error = rowtype_desc(s, t::INT4OID, -1).unwrap_err();
    assert_eq!(error.message, "type integer is not composite");
    let error = rowtype_desc(s, t::RECORDOID, -1).unwrap_err();
    assert_eq!(error.message, "record type has not been registered");
}
