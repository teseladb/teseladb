use super::*;
use crate::forms::{PgClass, PgConstraint};
use crate::testing::{index, kit, table};
use teseladb_rel_core::ids::pg_constraint as con;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{CacheId, Session};

fn add(s: &mut Session, form: &impl Form, catalog: Oid) {
    s.catalog().insert(s, catalog, form.row()).unwrap();
}

#[test]
fn a_relation_has_its_keys_and_its_replica_index() {
    let mut kit = kit();
    let s = &mut kit.session;
    let table = table(s, "t", &[("a", pg_type::INT4OID), ("b", pg_type::INT4OID)]);
    let key = index(s, table, "t_pkey", &[1], true);
    index(s, table, "t_b", &[2], false);
    let rel = s.relation(table).unwrap();
    assert_eq!(key_indexes(s, &rel).unwrap(), (key, key));
    assert_eq!(rel.primary_key, [1]);
}

#[test]
fn an_exclusion_says_how_each_column_is_compared() {
    let mut kit = kit();
    let s = &mut kit.session;
    let table = table(s, "t", &[("a", pg_type::INT4OID)]);
    let index = index(s, table, "t_a", &[1], false);
    let rel = s.relation(index).unwrap();
    let error = exclusion_info(s, &rel).unwrap_err();
    assert_eq!(error.message, "exclusion constraint record missing for rel t_a");
    let form = PgConstraint {
        oid: Oid(30000),
        conname: "t_a".to_owned(),
        contype: con::CONSTRAINT_EXCLUSION,
        conrelid: table,
        conindid: index,
        conexclop: Some(vec![Oid(96)]),
        ..PgConstraint::default()
    };
    add(s, &form, PgConstraint::CATALOG);
    let key = PgConstraint {
        oid: Oid(30001),
        conname: "t_fk".to_owned(),
        contype: con::CONSTRAINT_FOREIGN,
        conrelid: table,
        ..PgConstraint::default()
    };
    add(s, &key, PgConstraint::CATALOG);
    crate::increment(s).unwrap();
    let found = exclusion_info(s, &rel).unwrap();
    let equal = teseladb_rel_core::functions::F_INT4EQ;
    assert_eq!(found, [Exclusion { operator: Oid(96), function: equal, strategy: 3 }]);
    let keys = foreign_keys(s, table).unwrap();
    assert_eq!(keys.iter().map(|k| k.conname.as_str()).collect::<Vec<_>>(), ["t_fk"]);
    assert!(statistics_objects(s, table).unwrap().is_empty());
    let info = rel.index.clone().unwrap();
    assert!(index_expressions(&info).unwrap().is_empty());
    assert!(index_predicate(&info).unwrap().is_empty());
}

/// A domain that is not of the initial catalogs.
fn domain(s: &mut Session, oid: Oid, base: Oid) {
    let of = PgType::of(&s.need(CacheId::Typeoid, &[base.into()]).unwrap()).unwrap();
    let form = PgType {
        oid,
        typname: format!("d{oid}"),
        typtype: pg_type::TYPTYPE_DOMAIN,
        typbasetype: base,
        typarray: Oid::INVALID,
        ..of
    };
    s.catalog().insert(s, PgType::CATALOG, form.row()).unwrap();
}

#[test]
fn a_domain_is_kept_as_the_type_under_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    let bases = [
        pg_type::BOOLOID,
        pg_type::INT4OID,
        pg_type::DATEOID,
        pg_type::FLOAT4OID,
        pg_type::FLOAT8OID,
        pg_type::TEXTOID,
    ];
    for (i, base) in bases.into_iter().enumerate() {
        let (first, second) = (Oid(20_000 + 2 * i as u32), Oid(20_001 + 2 * i as u32));
        domain(s, first, base);
        domain(s, second, first);
        crate::increment(s).unwrap();
        let layout = s.type_info(base).unwrap().layout;
        assert_eq!(s.type_info(first).unwrap().layout, layout, "{base}");
        assert_eq!(s.type_info(second).unwrap().layout, layout, "{base}");
    }
}

/// The version of a column is one of its options, and a relation notes every write of its rows.
#[test]
fn a_relation_knows_the_versions_of_its_columns_and_its_writes() {
    let mut kit = kit();
    let columns = [("a", pg_type::INT4OID), ("b", pg_type::INT8OID)];
    let s = &mut kit.session;
    let (catalog, txn) = (s.catalog(), s.txn());
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let table = crate::testing::relation(s, "t", b'r', &columns);
    crate::syscache::increment(s).unwrap();
    let first = s.relation(table).unwrap();
    assert_eq!((first.desc.version(2), first.desc.attributes[1].kept), (0, None));
    let row = s.need(CacheId::Attnum, &[table.into(), 2i16.into()]).unwrap();
    let old = PgAttribute::of(&row).unwrap();
    let options = Some(vec!["n_distinct=5".to_owned(), "pg_attver=1234".to_owned()]);
    let new = PgAttribute { attisdropped: true, attoptions: options, ..old.clone() };
    catalog.update(s, PgAttribute::CATALOG, new.row()).unwrap();
    crate::syscache::increment(s).unwrap();
    let second = s.relation(table).unwrap();
    assert_eq!((second.desc.version(1), second.desc.version(2)), (0, 1234));
    assert_eq!(second.desc.attributes[1].kept.map(|l| l.length), Some(8));
    catalog.update(s, PgAttribute::CATALOG, old.row()).unwrap();
    crate::syscache::increment(s).unwrap();
    let third = s.relation(table).unwrap();
    assert_eq!((&third.desc, &third.row), (&first.desc, &first.row));
    assert!(first.changes != second.changes && first.changes != third.changes);
    crate::syscache::increment(s).unwrap();
    assert_eq!(s.relation(table).unwrap().changes, third.changes);
    let class = PgClass::of(&first.row).unwrap();
    catalog.update(s, PgClass::CATALOG, class.row()).unwrap();
    crate::syscache::increment(s).unwrap();
    assert!(s.relation(table).unwrap().changes != third.changes);
    assert_eq!(
        version(&["pg_attver=".to_owned()]).unwrap_err().message,
        "could not parse attribute version \"\""
    );
}
