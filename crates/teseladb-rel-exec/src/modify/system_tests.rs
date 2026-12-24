//! The system columns `RETURNING` gives. The values and the errors are those of the reference for the same statements.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Row, SqlResult, states};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    LockClauseStrength, ModifyTable, Node, OnConflictAction, PlannedStmt, Var, VarReturningType,
};
use teseladb_rel_testkit::Kit;

use super::merge_tests::{add, over, partitions};
use super::tests::{equal, functions, insert, on_conflict, remove, statement, update};
use super::trigger_tests::{BEFORE, ROW, UPDATE, given, kit, plain};
use crate::execute;
use crate::node::tests::{int, targets, var};

const XMIN: i16 = -2;
const XMAX: i16 = -4;

fn system(varattno: i16, varreturningtype: VarReturningType) -> Node {
    let (varno, vartype, vartypmod) = (1, t::XIDOID, -1);
    Var { varno, varattno, vartype, vartypmod, varreturningtype, ..Var::default() }.into()
}

/// `returning xmax, old.xmax`
fn holders() -> Vec<Node> {
    use VarReturningType::{VarReturningDefault, VarReturningOld};
    vec![system(XMAX, VarReturningDefault), system(XMAX, VarReturningOld)]
}

fn given_rows(kit: &mut Kit, stmt: PlannedStmt) -> SqlResult<Vec<Row>> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([]))?;
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    Ok(dest.rows)
}

/// Whether each `xmax` of the only row is of the transaction.
fn mine(kit: &mut Kit, m: Oid, node: ModifyTable) -> [Option<bool>; 2] {
    let rows = given_rows(kit, statement(m, node.operation, node)).unwrap();
    let s = &mut kit.session;
    let xid = Oid(s.txn().xid(s).unwrap() as u32);
    let [row] = &rows[..] else { panic!("{rows:?}") };
    [0, 1].map(|at| {
        let found = row.0[at].as_ref()?.as_oid().unwrap();
        assert!(found == xid || found == Oid(0));
        Some(found == xid)
    })
}

#[test]
fn who_holds_a_row() {
    let (mut kit, m) = kit();
    let first = || Some(equal(var(1, 1), int(1)));
    let (yes, no) = (Some(true), Some(false));
    assert_eq!(mine(&mut kit, m, insert(&[(3, Some(30))], holders())), [no, None]);
    assert_eq!(mine(&mut kit, m, update(2, int(5), first(), holders())), [no, yes]);

    let again = |kit: &mut Kit, action, lock| {
        let node = ModifyTable {
            on_conflict_set: targets(vec![int(7)]),
            on_conflict_cols: vec![Node::IntItem(2)],
            on_conflict_lock_strength: lock,
            ..insert(&[(1, Some(5))], holders())
        };
        let node = on_conflict(kit, m, action, node);
        mine(kit, m, node)
    };
    let (none, lock) = (LockClauseStrength::LcsNone, LockClauseStrength::LcsForupdate);
    assert_eq!(again(&mut kit, OnConflictAction::OnconflictUpdate, none), [yes, yes]);
    assert_eq!(again(&mut kit, OnConflictAction::OnconflictSelect, none), [no, no]);
    assert_eq!(again(&mut kit, OnConflictAction::OnconflictSelect, lock), [yes, yes]);

    given(&mut kit, m, "a_br", ROW | BEFORE | UPDATE, plain);
    assert_eq!(mine(&mut kit, m, update(2, int(6), first(), holders())), [yes, yes]);
    assert_eq!(mine(&mut kit, m, remove(first(), holders())), [yes, yes]);
}

#[test]
fn a_row_that_goes_as_it_is_to_a_partition_has_no_transaction() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    let add = |a, column| {
        let mut node = add(&[(a, 5)]);
        let list = targets(vec![column]);
        node.plan.targetlist.clone_from(&list);
        node.returning_lists = vec![Node::List(list)];
        over(tables, node)
    };
    let who = || system(XMIN, VarReturningType::VarReturningDefault);
    // The columns of the second partition are in other places.
    assert_eq!(given_rows(&mut kit, add(11, who())).unwrap().len(), 1);
    let error = given_rows(&mut kit, add(1, who())).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    assert_eq!(error.message, "cannot retrieve a system column in this context");
    let table = Var { varno: 1, varattno: -6, vartype: t::OIDOID, vartypmod: -1, ..Var::default() };
    let rows = given_rows(&mut kit, add(2, table.into())).unwrap();
    assert_eq!(rows[0].0, [Some(tables[1].into())]);
}
