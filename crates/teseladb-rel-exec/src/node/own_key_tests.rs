//! Which scans of a whole table are known to look for one row.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, functions as f};
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, Node, NullTest, NullTestType, OpExpr, Param, ParamKind, Plan, Scan,
    SeqScan, Var,
};
use teseladb_rel_testkit::{Kit, Unserving};

use super::own_key::own_key;
use super::scan_tests::{classes, over};
use super::tests::{EQ, FUNCTIONS, GT, LT, PLUS, int, op, param, plan, rows, var};
use crate::state::EState;

/// The class of operators of `integer`, and `integer = bigint` with its commutator.
const INT4_OPS: Oid = Oid(1978);
const INT48EQ: Oid = Oid(15);

/// A table whose key is `(b, a)`, of the columns `a`, `b` and `c`, and one whose key is its first column.
fn tables() -> (Kit, Oid, Oid) {
    let mut kit = Kit::new(FUNCTIONS);
    let columns = [("a", t::INT4OID), ("b", t::INT4OID), ("c", t::INT4OID)];
    let mut table = |name: &str, key: &[&str]| {
        let table = kit.table(name, &columns, key);
        let row = |a: i32| vec![Some(a.into()), Some((a % 3).into()), None];
        kit.rows(table, (1..=10).map(row).collect());
        let index = kit.session.relation(table).unwrap().indexes[0];
        classes(&mut kit, index, &vec![INT4_OPS; key.len()]);
        table
    };
    let both = table("both", &["b", "a"]);
    let one = table("one", &["a"]);
    (kit, both, one)
}

fn given(id: i32) -> Node {
    let (paramkind, paramtypmod) = (ParamKind::ParamExtern, -1);
    Param { paramkind, paramid: id, paramtype: t::INT4OID, paramtypmod, ..Param::default() }.into()
}

/// What the key of a scan with some conditions has to be, if it is known. The first parameter of the statement is 7.
fn known(kit: &mut Kit, table: Oid, qual: Vec<Node>) -> Option<Vec<(i16, Option<Datum>)>> {
    asked(kit, table, Scan { plan: Plan { qual, ..plan(vec![]) }, scanrelid: 1 }, false)
}

fn asked(
    kit: &mut Kit,
    table: Oid,
    scan: Scan,
    measured: bool,
) -> Option<Vec<(i16, Option<Datum>)>> {
    let stmt = over(table, SeqScan { scan: scan.clone() }, 1);
    let mut es = EState::new(Rc::new(stmt), Rc::new([(t::INT4OID, Some(Datum::from(7)))]));
    es.measure.on = measured;
    let rel = kit.session.relation(table).unwrap();
    let key = own_key(&mut kit.session, &Rc::new(es), &rel, &scan).unwrap()?;
    assert_eq!(Some(&key.index), rel.indexes.first());
    Some(key.keys.into_iter().map(|k| (k.column, k.argument)).collect())
}

fn value(n: i32) -> Option<Datum> {
    Some(n.into())
}

#[test]
fn a_condition_that_says_the_whole_key_looks_for_its_row() {
    let (mut kit, both, one) = tables();
    let kit = &mut kit;
    let found = Some(vec![(1, value(5))]);
    assert_eq!(known(kit, one, vec![op(EQ, var(1, 1), int(5))]), found);
    assert_eq!(known(kit, one, vec![op(EQ, int(5), var(1, 1))]), found);
    assert_eq!(known(kit, one, vec![op(EQ, var(1, 1), given(1))]), Some(vec![(1, value(7))]));
    assert_eq!(known(kit, one, vec![op(EQ, var(1, 1), int(None))]), Some(vec![(1, None)]));
    // The columns in the order of the key, whatever that of the conditions is.
    let (a, b) = (op(EQ, var(1, 1), int(4)), op(EQ, var(1, 2), int(1)));
    let found = Some(vec![(1, value(1)), (2, value(4))]);
    assert_eq!(known(kit, both, vec![a.clone(), b.clone()]), found);
    assert_eq!(known(kit, both, vec![b.clone(), a.clone()]), found);
    // A column of the key alone does not say it.
    assert_eq!(known(kit, both, vec![a]), None);
    assert_eq!(known(kit, both, vec![b]), None);
}

#[test]
fn a_value_of_another_type_of_the_same_family_is_looked_for_too() {
    let (mut kit, _, one) = tables();
    let (opno, opfuncid, opresulttype) = (INT48EQ, f::F_INT48EQ, t::BOOLOID);
    let wide = teseladb_rel_nodes::Const {
        consttype: t::INT8OID,
        constvalue: Some(5i64.into()),
        ..Default::default()
    };
    let args = vec![var(1, 1), wide.into()];
    let qual = OpExpr { opno, opfuncid, opresulttype, args, ..OpExpr::default() };
    assert_eq!(known(&mut kit, one, vec![qual.into()]), Some(vec![(1, Some(5i64.into()))]));
}

#[test]
fn conditions_that_do_not_say_one_key_leave_the_scan_as_it_is() {
    let (mut kit, _, one) = tables();
    let equal = || op(EQ, var(1, 1), int(5));
    let either = BoolExpr {
        boolop: BoolExprType::OrExpr,
        args: vec![equal(), op(EQ, var(1, 1), int(6))],
        ..BoolExpr::default()
    };
    let above = Var { varlevelsup: 1, ..Var { varno: 1, varattno: 1, ..Var::default() } };
    for qual in [
        op(GT, var(1, 1), int(5)),
        op(EQ, var(1, 3), int(5)),
        op(EQ, var(1, 1), var(1, 2)),
        op(EQ, var(2, 1), int(5)),
        op(EQ, var(1, 1), op(PLUS, int(1), int(2))),
        // What another part of the plan gives can change from one scan to the next.
        op(EQ, var(1, 1), param(0, t::INT4OID)),
        op(EQ, above.into(), int(5)),
        either.into(),
    ] {
        assert_eq!(known(&mut kit, one, vec![qual]), None);
    }
    assert_eq!(known(&mut kit, one, vec![]), None);
}

#[test]
fn a_condition_looked_at_before_the_key_stops_it_if_someone_could_tell() {
    let (mut kit, _, one) = tables();
    let kit = &mut kit;
    let equal = || op(EQ, var(1, 1), int(5));
    let found = Some(vec![(1, value(5))]);
    let is_null = NullTest {
        arg: Some(var(1, 3)),
        nulltesttype: NullTestType::IsNull,
        ..NullTest::default()
    };
    // `<` and `is null` say nothing and do not fail; a sum can be too large.
    assert_eq!(known(kit, one, vec![op(LT, var(1, 2), int(3)), equal()]), found);
    assert_eq!(known(kit, one, vec![is_null.into(), equal()]), found);
    let sum = || op(EQ, op(PLUS, var(1, 2), int(1)), int(2));
    assert_eq!(known(kit, one, vec![sum(), equal()]), None);
    // After the key it is only looked at for the row found, as in any scan.
    assert_eq!(known(kit, one, vec![equal(), sum()]), found);
}

#[test]
fn a_scan_that_is_measured_or_shared_or_whose_index_lacks_rows_reads_them_all() {
    let (mut kit, _, one) = tables();
    let kit = &mut kit;
    let qual = || vec![op(EQ, var(1, 1), int(5))];
    let scan = |parallel_aware| Scan {
        plan: Plan { qual: qual(), parallel_aware, ..plan(vec![]) },
        scanrelid: 1,
    };
    assert!(asked(kit, one, scan(false), false).is_some());
    assert_eq!(asked(kit, one, scan(false), true), None);
    assert_eq!(asked(kit, one, scan(true), false), None);
    let index = kit.session.relation(one).unwrap().indexes[0];
    kit.session.slot::<Unserving>().0.insert(index);
    assert_eq!(known(kit, one, qual()), None);
}

#[test]
fn the_rows_are_those_of_the_whole_scan() {
    let (mut kit, both, one) = tables();
    let kit = &mut kit;
    let mut found = |table, qual: Vec<Node>| {
        let scan = Scan { plan: Plan { qual, ..plan(vec![var(1, 1), var(1, 2)]) }, scanrelid: 1 };
        rows(kit, over(table, SeqScan { scan }, 0)).unwrap()
    };
    let equal = |column, n: i32| op(EQ, var(1, column), int(n));
    assert_eq!(found(one, vec![equal(1, 5)]), [[Some(5), Some(2)]]);
    assert_eq!(found(one, vec![equal(1, 5), equal(2, 2)]), [[Some(5), Some(2)]]);
    assert!(found(one, vec![equal(1, 5), equal(2, 1)]).is_empty());
    assert!(found(one, vec![equal(1, 11)]).is_empty());
    assert!(found(one, vec![op(EQ, var(1, 1), int(None))]).is_empty());
    assert_eq!(found(both, vec![equal(1, 4), equal(2, 1)]), [[Some(4), Some(1)]]);
    assert!(found(both, vec![equal(1, 4), equal(2, 2)]).is_empty());
}
