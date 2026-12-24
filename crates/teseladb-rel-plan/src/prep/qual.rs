//! Translated from optimizer/prep/prepqual.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{BoolExprType, BoolTestType, Node, NullTestType};

use crate::util::catalog;
use crate::util::make::{and_clause, args_of, bool_const, is_and, not_clause, or_clause};

/// The opposite of a clause, with the `NOT` as far down as it goes.
pub fn negate_clause(s: &mut Session, node: Node) -> SqlResult<Node> {
    s.check_stack()?;
    Ok(match node {
        Node::Null => return Err(SqlError::internal("can't negate an empty subexpression")),
        Node::Const(c) => match c.constvalue {
            None => bool_const(None),
            Some(value) => bool_const(Some(!value.as_bool()?)),
        },
        Node::OpExpr(mut e) => {
            let negator = catalog::negator(s, e.opno)?;
            if !negator.is_valid() {
                return Ok(not_clause(Node::OpExpr(e)));
            }
            (e.opno, e.opfuncid) = (negator, Oid::INVALID);
            Node::OpExpr(e)
        }
        Node::ScalarArrayOpExpr(mut e) => {
            let negator = catalog::negator(s, e.opno)?;
            if !negator.is_valid() {
                return Ok(not_clause(Node::ScalarArrayOpExpr(e)));
            }
            (e.opno, e.use_or) = (negator, !e.use_or);
            (e.opfuncid, e.hashfuncid, e.negfuncid) = (Oid::INVALID, Oid::INVALID, Oid::INVALID);
            Node::ScalarArrayOpExpr(e)
        }
        Node::BoolExpr(mut e) => {
            if e.boolop == BoolExprType::NotExpr {
                if e.args.is_empty() {
                    return Err(SqlError::internal("can't negate an empty subexpression"));
                }
                return Ok(e.args.swap_remove(0));
            }
            let args =
                e.args.into_iter().map(|a| negate_clause(s, a)).collect::<SqlResult<Vec<_>>>()?;
            if e.boolop == BoolExprType::AndExpr { or_clause(args) } else { and_clause(args) }
        }
        Node::NullTest(mut e) if !e.argisrow => {
            e.nulltesttype = match e.nulltesttype {
                NullTestType::IsNull => NullTestType::IsNotNull,
                NullTestType::IsNotNull => NullTestType::IsNull,
            };
            Node::NullTest(e)
        }
        Node::BooleanTest(mut e) => {
            e.booltesttype = match e.booltesttype {
                BoolTestType::IsTrue => BoolTestType::IsNotTrue,
                BoolTestType::IsNotTrue => BoolTestType::IsTrue,
                BoolTestType::IsFalse => BoolTestType::IsNotFalse,
                BoolTestType::IsNotFalse => BoolTestType::IsFalse,
                BoolTestType::IsUnknown => BoolTestType::IsNotUnknown,
                BoolTestType::IsNotUnknown => BoolTestType::IsUnknown,
            };
            Node::BooleanTest(e)
        }
        node => not_clause(node),
    })
}

/// Takes out of an `OR` what all its arms have, and the constants that say nothing. In a `WHERE` a null is false; in a
/// `CHECK` it is true.
pub fn canonicalize_qual(s: &mut Session, qual: Node, is_check: bool) -> SqlResult<Node> {
    find_duplicate_ors(s, qual, is_check)
}

/// The clauses with those of the inner `AND`, or `OR`, in their place.
fn pull(args: Vec<Node>, boolop: BoolExprType) -> Vec<Node> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        match arg {
            Node::BoolExpr(e) if e.boolop == boolop => out.extend(pull(e.args, boolop)),
            arg => out.push(arg),
        }
    }
    out
}

fn find_duplicate_ors(s: &mut Session, qual: Node, is_check: bool) -> SqlResult<Node> {
    s.check_stack()?;
    let e = match qual {
        Node::BoolExpr(e) if e.boolop != BoolExprType::NotExpr => e,
        qual => return Ok(qual),
    };
    // A null counts as this; the constants equal to the neutral one are left out and another decides the clause.
    let (null, neutral) = (is_check, e.boolop == BoolExprType::AndExpr);
    let mut args = Vec::with_capacity(e.args.len());
    for arg in e.args {
        let arg = find_duplicate_ors(s, arg, is_check)?;
        if let Node::Const(c) = &arg {
            let value = match &c.constvalue {
                None => null,
                Some(Datum::Bool(value)) => *value,
                Some(other) => other.as_bool()?,
            };
            if value == neutral {
                continue;
            }
            return Ok(bool_const(Some(value)));
        }
        args.push(arg);
    }
    let mut args = pull(args, e.boolop);
    if e.boolop == BoolExprType::OrExpr {
        return Ok(process_duplicate_ors(args));
    }
    Ok(match args.len() {
        0 => bool_const(Some(true)),
        1 => args.swap_remove(0),
        _ => and_clause(args),
    })
}

/// `(A AND B) OR (A AND C)` is `A AND (B OR C)`.
fn process_duplicate_ors(mut arms: Vec<Node>) -> Node {
    if arms.is_empty() {
        return bool_const(Some(false));
    }
    if arms.len() == 1 {
        return arms.swap_remove(0);
    }
    fn parts(arm: &Node) -> &[Node] {
        args_of(arm, BoolExprType::AndExpr).unwrap_or(std::slice::from_ref(arm))
    }
    // The first of the shortest; an arm that is not an `AND` is the reference as soon as it is seen.
    let mut reference: &[Node] = &[];
    for arm in &arms {
        let parts = parts(arm);
        if !is_and(arm) {
            reference = parts;
            break;
        }
        if reference.is_empty() || parts.len() < reference.len() {
            reference = parts;
        }
    }
    let mut winners: Vec<Node> = Vec::new();
    for clause in reference {
        if !winners.contains(clause) && arms.iter().all(|arm| parts(arm).contains(clause)) {
            winners.push(clause.clone());
        }
    }
    if winners.is_empty() {
        return or_clause(arms);
    }
    let mut rest = Vec::with_capacity(arms.len());
    for arm in &arms {
        let mut left: Vec<Node> =
            parts(arm).iter().filter(|p| !winners.contains(p)).cloned().collect();
        match left.len() {
            // This arm asks for the winners and nothing else, so the others add nothing.
            0 => {
                rest.clear();
                break;
            }
            1 => rest.push(left.swap_remove(0)),
            _ => rest.push(and_clause(left)),
        }
    }
    match rest.len() {
        0 => {}
        1 => winners.append(&mut rest),
        _ => winners.push(or_clause(pull(rest, BoolExprType::OrExpr))),
    }
    if winners.len() == 1 {
        return winners.swap_remove(0);
    }
    and_clause(pull(winners, BoolExprType::AndExpr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::BOOLOID;
    use teseladb_rel_nodes::{BooleanTest, NullTest, OpExpr, ScalarArrayOpExpr, Var};
    use teseladb_rel_testkit::Kit;

    fn v(attno: i16) -> Node {
        Var { varno: 1, varattno: attno, vartype: BOOLOID, ..Var::default() }.into()
    }

    fn and(args: &[Node]) -> Node {
        and_clause(args.to_vec())
    }

    fn or(args: &[Node]) -> Node {
        or_clause(args.to_vec())
    }

    fn canonical(qual: Node, is_check: bool) -> Node {
        canonicalize_qual(&mut Kit::new(&[]).session, qual, is_check).unwrap()
    }

    fn negated(node: Node) -> Node {
        negate_clause(&mut Kit::new(&[]).session, node).unwrap()
    }

    #[test]
    fn what_every_arm_has_goes_out_of_the_or() {
        let (a, b, c) = (v(1), v(2), v(3));
        let qual = or(&[and(&[a.clone(), b.clone()]), and(&[a.clone(), c.clone()])]);
        assert_eq!(canonical(qual, false), and(&[a.clone(), or(&[b.clone(), c])]));
        // One arm asks for less than the others: only it is left.
        assert_eq!(canonical(or(&[and(&[a.clone(), b.clone()]), a.clone()]), false), a);
        let apart = or(&[a, b]);
        assert_eq!(canonical(apart.clone(), false), apart);
    }

    #[test]
    fn inner_clauses_of_the_same_kind_are_flat() {
        let (a, b, c) = (v(1), v(2), v(3));
        let qual = and(&[a.clone(), and(&[b.clone(), c.clone()])]);
        assert_eq!(canonical(qual, false), and(&[a.clone(), b.clone(), c.clone()]));
        let qual = or(&[or(&[a.clone(), b.clone()]), c.clone()]);
        assert_eq!(canonical(qual, false), or(&[a, b, c]));
    }

    #[test]
    fn a_null_is_false_in_a_where_and_true_in_a_check() {
        let (a, null) = (v(1), bool_const(None));
        let (t, f) = (bool_const(Some(true)), bool_const(Some(false)));
        assert_eq!(canonical(or(&[a.clone(), null.clone()]), false), a);
        assert_eq!(canonical(or(&[a.clone(), null.clone()]), true), t);
        assert_eq!(canonical(and(&[a.clone(), null.clone()]), false), f);
        assert_eq!(canonical(and(&[a.clone(), null]), true), a);
        assert_eq!(canonical(or(std::slice::from_ref(&f)), false), f);
        assert_eq!(canonical(and(std::slice::from_ref(&t)), false), t);
    }

    #[test]
    fn a_negation_goes_down_to_the_operators() {
        let less = |opno| {
            Node::from(OpExpr { opno: Oid(opno), args: vec![v(1), v(2)], ..OpExpr::default() })
        };
        assert_eq!(negated(less(97)), less(525));
        assert_eq!(negated(and(&[less(97), v(3)])), or(&[less(525), not_clause(v(3))]));
        assert_eq!(negated(not_clause(v(1))), v(1));
        let any = |opno, use_or| {
            Node::from(ScalarArrayOpExpr {
                opno: Oid(opno),
                use_or,
                ..ScalarArrayOpExpr::default()
            })
        };
        assert_eq!(negated(any(96, true)), any(518, false));
        assert_eq!(negated(bool_const(Some(true))), bool_const(Some(false)));
        assert_eq!(negated(bool_const(None)), bool_const(None));
    }

    #[test]
    fn a_test_of_null_has_an_opposite_only_when_it_is_not_of_a_row() {
        let test = |nulltesttype, argisrow| {
            Node::from(NullTest { arg: Some(v(1)), nulltesttype, argisrow, location: -1 })
        };
        assert_eq!(
            negated(test(NullTestType::IsNull, false)),
            test(NullTestType::IsNotNull, false)
        );
        let row = test(NullTestType::IsNull, true);
        assert_eq!(negated(row.clone()), not_clause(row));
        let is =
            |booltesttype| Node::from(BooleanTest { arg: Some(v(1)), booltesttype, location: -1 });
        assert_eq!(negated(is(BoolTestType::IsUnknown)), is(BoolTestType::IsNotUnknown));
        assert_eq!(negated(is(BoolTestType::IsNotFalse)), is(BoolTestType::IsFalse));
    }
}
