use super::*;
use teseladb_rel_core::services::{
    Direction, Isolation, SampleSpec, ScanKey, ScanSpec, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{CacheId, functions, states};

fn kit() -> (Kit, Oid) {
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("id", pg_type::INT4OID), ("name", pg_type::TEXTOID)], &["id"]);
    kit.rows(
        table,
        (1..=5).rev().map(|i| vec![Some(i.into()), Some(format!("n{i}").into())]).collect(),
    );
    (kit, table)
}

fn ids(kit: &mut Kit, table: Oid, spec: ScanSpec) -> Vec<i32> {
    let rel = kit.session.relation(table).unwrap();
    let direction = spec.direction;
    let store = kit.session.store();
    let mut scan = store.scan(&mut kit.session, &rel, spec).unwrap();
    let rows = std::iter::from_fn(|| scan.next(&mut kit.session, direction).unwrap());
    rows.map(|r| r.row.need(1).unwrap().as_i32().unwrap()).collect()
}

#[test]
fn the_catalogs_describe_themselves_and_the_tables() {
    let (mut kit, table) = kit();
    let class = kit.session.relation(pg_class::RELATION_RELATION_ID).unwrap();
    assert_eq!((class.name.as_str(), class.desc.len(), class.indexes.len()), ("pg_class", 34, 3));
    let row = kit.session.need(CacheId::Relnamensp, &["t".into(), Oid(2200).into()]).unwrap();
    assert_eq!(row.oid(pg_class::OID).unwrap(), table);
    let rel = kit.session.relation(table).unwrap();
    assert_eq!((rel.indexes.len(), rel.primary_key.as_slice()), (1, &[1i16][..]));
    assert_eq!(kit.session.type_info(pg_type::INT4OID).unwrap().array, pg_type::INT4ARRAYOID);
    assert!(kit.session.lookup(CacheId::Typeoid, &[Oid(9).into()]).unwrap().is_none());
}

#[test]
fn the_values_of_a_domain_are_those_of_the_type_under_it() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    for base in [pg_type::INT4OID, pg_type::FLOAT8OID, pg_type::BOOLOID, pg_type::TEXTOID] {
        let oid = s.catalog().new_oid(s, pg_type::TYPE_RELATION_ID).unwrap();
        let info = s.type_info(base).unwrap();
        let row = (*info.row)
            .clone()
            .with(pg_type::OID, Some(oid.into()))
            .with(pg_type::TYPNAME, Some(format!("d{base}").into()))
            .with(pg_type::TYPTYPE, Some(pg_type::TYPTYPE_DOMAIN.into()))
            .with(pg_type::TYPBASETYPE, Some(base.into()));
        s.catalog().insert(s, pg_type::TYPE_RELATION_ID, row).unwrap();
        assert_eq!(s.type_info(oid).unwrap().layout, info.layout);
    }
}

#[test]
fn a_function_is_called_by_its_identifier() {
    let mut kit =
        Kit::new(&[("int4pl", |_, call| Ok(Some((call.arg_i32(0)? + call.arg_i32(1)?).into())))]);
    let sum =
        kit.session.call(functions::F_INT4PL, Oid::INVALID, &[Some(2.into()), Some(3.into())]);
    assert_eq!(sum.unwrap(), Some(5.into()));
    assert_eq!(
        kit.session.call(functions::F_INT4PL, Oid::INVALID, &[None, Some(3.into())]).unwrap(),
        None
    );
    let missing =
        kit.session.call(functions::F_INT4MI, Oid::INVALID, &[Some(2.into()), Some(3.into())]);
    assert_eq!(missing.unwrap_err().code, states::FEATURE_NOT_SUPPORTED);
}

#[test]
fn a_scan_follows_its_index_and_its_conditions() {
    let (mut kit, table) = kit();
    let index = kit.session.relation(table).unwrap().indexes[0];
    assert_eq!(ids(&mut kit, table, ScanSpec::default()), [1, 2, 3, 4, 5]);
    let key = |strategy, n: i32| ScanKey {
        column: 1,
        strategy,
        subtype: pg_type::INT4OID,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument: Some(n.into()),
        any_of: false,
    };
    let keys = vec![key(4, 2), key(1, 5)];
    let spec = ScanSpec {
        index: Some(index),
        keys,
        direction: Direction::Backward,
        ..ScanSpec::default()
    };
    assert_eq!(ids(&mut kit, table, spec), [4, 3, 2]);
}

#[test]
fn a_duplicate_is_told_and_a_transaction_undoes() {
    let (mut kit, table) = kit();
    let rel = kit.session.relation(table).unwrap();
    let (store, txn) = (kit.session.store(), kit.session.txn());
    let s = &mut kit.session;
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let again = store.insert(s, &rel, &Row(vec![Some(3.into()), None]), None).unwrap();
    let WriteOutcome::Duplicate { existing: Some(id), .. } = again else { panic!("{again:?}") };
    txn.sub_begin(s).unwrap();
    assert!(matches!(
        store.delete(s, &rel, &id, WaitPolicy::Block).unwrap(),
        WriteOutcome::Done(_)
    ));
    assert!(store.fetch(s, &rel, &id).unwrap().is_none());
    txn.sub_abort(s).unwrap();
    assert!(store.fetch(s, &rel, &id).unwrap().is_some());
    txn.rollback(s).unwrap();
    assert_eq!(ids(&mut kit, table, ScanSpec::default()).len(), 5);
}

#[test]
fn an_arbiter_is_looked_at_before_the_other_indexes() {
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("a", pg_type::INT4OID), ("b", pg_type::INT4OID)], &[]);
    let row = |a: i32, b: i32| Row(vec![Some(a.into()), Some(b.into())]);
    kit.rows(table, vec![row(1, 1).0, row(2, 2).0]);
    let indexes = [kit.index(table, "t_a", &[1], true), kit.index(table, "t_b", &[2], true)];
    let rel = kit.session.relation(table).unwrap();
    let store = kit.session.store();
    for arbiter in indexes {
        let both = store.insert(&mut kit.session, &rel, &row(1, 2), Some(&[arbiter])).unwrap();
        assert!(matches!(both, WriteOutcome::Duplicate { index, .. } if index == arbiter));
    }
}

#[test]
fn a_temporary_file_gives_back_what_it_was_given() {
    let (mut kit, _) = kit();
    let mut file = kit.session.store().temp_file(&mut kit.session).unwrap();
    assert_eq!(file.append(&mut kit.session, b"abc"), Ok(0));
    assert_eq!(file.append(&mut kit.session, b"de"), Ok(3));
    let mut two = [0; 2];
    file.read(&mut kit.session, 2, &mut two).unwrap();
    assert_eq!((&two, kit.temp_bytes()), (b"cd", 5));
    assert!(file.read(&mut kit.session, 4, &mut two).is_err());
}

#[test]
fn a_sample_is_the_same_with_the_same_seed() {
    let (mut kit, table) = kit();
    let rel = kit.session.relation(table).unwrap();
    let mut sample = |percent: f32, seed| {
        let spec = SampleSpec { args: vec![Some(percent.into())], seed, columns: None };
        let store = kit.session.store();
        let mut scan = store.sample(&mut kit.session, &rel, Oid(3313), &spec).unwrap();
        std::iter::from_fn(|| scan.next(&mut kit.session, Direction::Forward).unwrap()).count()
    };
    assert_eq!((sample(100.0, 1), sample(0.0, 1)), (5, 0));
    assert_eq!(sample(50.0, 7), sample(50.0, 7));
}

#[test]
fn a_function_that_calls_itself_without_end_is_stopped() {
    fn deeper(s: &Session, n: usize) -> SqlResult<usize> {
        s.check_stack()?;
        Ok(deeper(s, std::hint::black_box(n + 1))? + 1)
    }
    let mut kit = Kit::new(&[]);
    let error = deeper(&kit.session, 0).unwrap_err();
    assert_eq!(error.message, "stack depth limit exceeded");
    let says = |error: &SqlError, kilobytes: &str| {
        let hint = error.fields.hint.clone().unwrap_or_default();
        hint.contains(&format!("\"max_stack_depth\" (currently {kilobytes}kB), after"))
    };
    assert!(says(&error, "2048"));
    for (written, kilobytes) in [("100kB", "100"), ("3MB", "3072"), ("7", "7")] {
        kit.session.guc.set("max_stack_depth", written);
        assert!(says(&deeper(&kit.session, 0).unwrap_err(), kilobytes));
    }
}

#[test]
fn an_index_orders_its_columns_by_the_class_of_their_type() {
    let (mut kit, table) = kit();
    let index = kit.index(table, "t_name", &[2, 1], false);
    let info = kit.session.relation(index).unwrap().index.clone().unwrap();
    let families: Vec<Oid> = info
        .classes
        .iter()
        .map(|c| {
            let row = kit.session.need(CacheId::Claoid, &[(*c).into()]).unwrap();
            row.oid(pg_opclass::OPCINTYPE).unwrap()
        })
        .collect();
    assert_eq!(families, [pg_type::TEXTOID, pg_type::INT4OID]);
    assert_eq!(info.collations, [Oid(100), Oid::INVALID]);
}

#[test]
fn a_relation_has_the_size_it_is_given() {
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("id", Oid(23))], &["id"]);
    kit.sized(table, 3, 40.0);
    let relation = kit.session.relation(table).unwrap();
    let store = kit.session.store();
    assert_eq!(store.placement(&mut kit.session, &relation).unwrap().bytes, 3 * 8192);
    let tuples = relation.row.need(pg_class::RELTUPLES).and_then(Datum::as_f32);
    assert_eq!(tuples, Ok(40.0));
}
