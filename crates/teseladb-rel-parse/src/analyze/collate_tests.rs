//! Cases of the collations. The marks and the errors are those the reference gives for the columns `a text collate "C"`,
//! `b text collate "POSIX"` and `d text`.

use teseladb_rel_core::ids::{pg_collation as c, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError};
use teseladb_rel_nodes::{CollateExpr, Node, TargetEntry, Var};

use super::collate::*;
use super::oper::make_operator;
use super::state::ParseState;
use super::testing::kit;

const A: Oid = c::C_COLLATION_OID;
const B: Oid = Oid(951);
const D: Oid = c::DEFAULT_COLLATION_OID;

fn column(collation: Oid, location: i32) -> Node {
    let var = Var { varno: 1, varattno: 1, vartype: t::TEXTOID, ..Var::default() };
    Var { varcollid: collation, location, ..var }.into()
}

fn written(arg: Node, coll_oid: Oid, location: i32) -> Node {
    CollateExpr { arg: Some(arg), coll_oid, location }.into()
}

fn both(s: &mut Session, name: &str, left: Node, right: Node) -> Node {
    let mut p = ParseState::default();
    make_operator(s, &mut p, &[Node::string(name)], Some(left), Some(right), None, 9).unwrap()
}

fn marks(s: &mut Session, mut node: Node) -> Result<(Oid, Oid), SqlError> {
    let text = Some("select 0123456789012345678901234567890");
    let p = ParseState { text, ..ParseState::default() };
    assign_expr_collations(s, &p, &mut node)?;
    match node {
        Node::OpExpr(op) => Ok((op.opcollid, op.inputcollid)),
        _ => panic!("not an operator"),
    }
}

#[test]
fn an_operator_takes_the_collation_of_its_operands() {
    let mut kit = kit();
    let s = &mut kit.session;
    let none = Oid::INVALID;
    for (name, right, expected) in [
        ("||", column(B, 12), (none, none)),
        ("||", column(D, 12), (A, A)),
        ("||", written(column(B, 12), D, 14), (D, D)),
        ("<", column(D, 12), (none, A)),
    ] {
        let node = both(s, name, column(A, 7), right);
        assert_eq!(marks(s, node).unwrap(), expected);
    }
}

#[test]
fn two_collations_that_do_not_agree_are_an_error() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (one, other) = (written(column(D, 7), A, 9), written(column(D, 20), B, 24));
    let node = both(s, "<", one, other);
    let e = marks(s, node).unwrap_err();
    let message = "collation mismatch between explicit collations \"C\" and \"POSIX\"";
    assert_eq!((e.code.as_str(), &*e.message, e.fields.position), ("42P21", message, Some(25)));

    let text = Some("select a || b as x from c028 order by 1");
    let p = ParseState { text, ..ParseState::default() };
    let sum = both(s, "||", column(A, 7), column(B, 12));
    let entry = |ressortgroupref| {
        let expr = Some(sum.clone());
        Node::from(TargetEntry { expr, ressortgroupref, ..TargetEntry::default() })
    };
    // Only what orders the rows needs it.
    assert!(assign_expr_collations(s, &p, &mut entry(0)).is_ok());
    let e = assign_expr_collations(s, &p, &mut entry(1)).unwrap_err();
    let message = "collation mismatch between implicit collations \"C\" and \"POSIX\"";
    assert_eq!((e.code.as_str(), &*e.message, e.fields.position), ("42P21", message, Some(13)));
    assert!(e.fields.hint.is_some());

    let mut pair = [column(A, 7), column(B, 12)];
    assert_eq!(select_common_collation(s, &p, &mut pair, true).unwrap(), Oid::INVALID);
    assert!(select_common_collation(s, &p, &mut pair, false).is_err());
}
