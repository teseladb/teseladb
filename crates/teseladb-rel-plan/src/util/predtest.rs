//! Translated from optimizer/util/predtest.c and `get_op_index_interpretation` of utils/cache/lsyscache.c of the reference
//! (see NOTICE): whether some conditions say that others hold, or that they do not.
//!
//! In the strong sense a condition implies another when the second is true wherever the first is, and refutes it when it is
//! false there; the weak ones let null count as true for what is implied and as false for what is refuted.

use std::borrow::Cow;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_data::array;
use teseladb_rel_nodes::{
    BoolExprType, BoolTestType, Const, Node, NullTest, NullTestType, OpExpr, ScalarArrayOpExpr,
};

use super::catalog::{commutator, func_strict, func_volatile, negator, op_strict, opcode};
use super::clauses::array_len;
use super::const_fold::evaluate_expr;
use super::make::{args_of, constant};
use super::opfamily::{EQUAL, members_of};
use super::typcache::opfamily_member;
use crate::info::rel::AmRoutine;

/// `MAX_SAOP_ARRAY_SIZE`: a longer list is not looked at one by one.
const MAX_ARRAY: usize = 100;
/// `BooleanEqualOperator`.
const BOOLEAN_EQUAL: Oid = Oid(91);
/// `<>` after the five strategies of a B-tree: `COMPARE_NE`.
const NOT_EQUAL: i16 = 6;

/// `RC_implies_table`: with the operator of the condition as the row and the one of the predicate as the column, whether the
/// condition implies the predicate over the same values.
const IMPLIES: [[bool; 6]; 6] = [
    [true, true, false, false, false, true],
    [false, true, false, false, false, false],
    [false, true, true, true, false, false],
    [false, false, false, true, false, false],
    [false, false, false, true, true, true],
    [false, false, false, false, false, true],
];
/// `RC_refutes_table`.
const REFUTES: [[bool; 6]; 6] = [
    [false, false, true, true, true, false],
    [false, false, false, false, true, false],
    [true, false, false, false, true, true],
    [true, false, false, false, false, false],
    [true, true, true, false, false, false],
    [false, false, true, false, false, false],
];
/// `RC_implic_table`: the operator between the constant of the predicate and the one of the condition that proves it; 0 when
/// none does.
const IMPLIES_WHEN: [[i16; 6]; 6] = [
    [4, 4, 0, 0, 0, 4],
    [5, 4, 0, 0, 0, 5],
    [5, 4, 3, 2, 1, 6],
    [0, 0, 0, 2, 1, 1],
    [0, 0, 0, 2, 2, 2],
    [0, 0, 0, 0, 0, 3],
];
/// `RC_refute_table`.
const REFUTES_WHEN: [[i16; 6]; 6] = [
    [0, 0, 4, 4, 4, 0],
    [0, 0, 5, 5, 4, 0],
    [2, 1, 6, 5, 4, 3],
    [2, 1, 1, 0, 0, 0],
    [2, 2, 2, 0, 0, 0],
    [0, 0, 3, 0, 0, 0],
];

/// A condition, or some that hold together.
#[derive(Clone, Copy)]
enum Term<'a> {
    All(&'a [Node]),
    One(&'a Node),
}

/// `PredClass`, with the parts.
enum Class<'a> {
    And(Vec<Cow<'a, Node>>),
    Or(Vec<Cow<'a, Node>>),
    Atom(&'a Node),
}

/// Which way something is proved.
#[derive(Clone, Copy)]
struct Proof {
    refutes: bool,
    weak: bool,
}

/// `predicate_implied_by`: whether the conditions of `clauses` say that all of `predicates` hold.
pub fn implied_by(
    s: &mut Session,
    predicates: &[Node],
    clauses: &[Node],
    weak: bool,
) -> SqlResult<bool> {
    if predicates.is_empty() || clauses.is_empty() {
        return Ok(predicates.is_empty());
    }
    implied(s, term(clauses), term(predicates), weak)
}

/// `predicate_refuted_by`: whether the conditions of `clauses` say that some of `predicates` does not hold.
pub fn refuted_by(
    s: &mut Session,
    predicates: &[Node],
    clauses: &[Node],
    weak: bool,
) -> SqlResult<bool> {
    if predicates.is_empty() || clauses.is_empty() {
        return Ok(false);
    }
    refuted(s, term(clauses), term(predicates), weak)
}

fn term(list: &[Node]) -> Term<'_> {
    match list {
        [one] => Term::One(one),
        all => Term::All(all),
    }
}

type Test<'t> = &'t mut dyn FnMut(&mut Session, Term<'_>) -> SqlResult<bool>;

fn any(s: &mut Session, items: &[Cow<'_, Node>], test: Test<'_>) -> SqlResult<bool> {
    for item in items {
        if test(s, Term::One(item))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn all(s: &mut Session, items: &[Cow<'_, Node>], test: Test<'_>) -> SqlResult<bool> {
    for item in items {
        if !test(s, Term::One(item))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `predicate_implied_by_recurse`.
fn implied(s: &mut Session, clause: Term<'_>, pred: Term<'_>, weak: bool) -> SqlResult<bool> {
    s.check_stack()?;
    let mut by_clause = |s: &mut Session, item: Term<'_>| implied(s, clause, item, weak);
    let mut of_pred = |s: &mut Session, item: Term<'_>| implied(s, item, pred, weak);
    match (classify(s, clause)?, classify(s, pred)?) {
        (Class::And(_) | Class::Atom(_), Class::And(preds)) => all(s, &preds, &mut by_clause),
        (Class::And(clauses), Class::Or(preds)) => {
            // One of the arms may follow from all of them, or the whole from one of them.
            Ok(any(s, &preds, &mut by_clause)? || any(s, &clauses, &mut of_pred)?)
        }
        (Class::And(clauses), Class::Atom(_)) => any(s, &clauses, &mut of_pred),
        (Class::Or(clauses), Class::Or(preds)) => all(s, &clauses, &mut |s, one| {
            any(s, &preds, &mut |s, item| implied(s, one, item, weak))
        }),
        (Class::Or(clauses), _) => all(s, &clauses, &mut of_pred),
        (Class::Atom(_), Class::Or(preds)) => any(s, &preds, &mut by_clause),
        (Class::Atom(clause), Class::Atom(pred)) => implied_simple(s, pred, clause, weak),
    }
}

/// `predicate_refuted_by_recurse`.
fn refuted(s: &mut Session, clause: Term<'_>, pred: Term<'_>, weak: bool) -> SqlResult<bool> {
    s.check_stack()?;
    let mut by_clause = |s: &mut Session, item: Term<'_>| refuted(s, clause, item, weak);
    let mut of_pred = |s: &mut Session, item: Term<'_>| refuted(s, item, pred, weak);
    let (clauses, preds) = (classify(s, clause)?, classify(s, pred)?);
    if let Class::Atom(node) = clauses
        && let Some(arg) = strong_not_arg(node)
        && implied(s, pred, Term::One(arg), !weak)?
    {
        return Ok(true);
    }
    // `NOT x` does not hold where `x` does.
    if let Class::Atom(node) = preds
        && let Some(arg) = not_arg(node)
        && implied(s, clause, Term::One(arg), false)?
    {
        return Ok(true);
    }
    match (clauses, preds) {
        (Class::And(clauses), Class::And(preds)) => {
            Ok(any(s, &preds, &mut by_clause)? || any(s, &clauses, &mut of_pred)?)
        }
        (_, Class::Or(preds)) => all(s, &preds, &mut by_clause),
        (Class::And(clauses), Class::Atom(_)) => any(s, &clauses, &mut of_pred),
        (Class::Or(clauses), Class::And(preds)) => all(s, &clauses, &mut |s, one| {
            any(s, &preds, &mut |s, item| refuted(s, one, item, weak))
        }),
        (Class::Or(clauses), Class::Atom(_)) => all(s, &clauses, &mut of_pred),
        (Class::Atom(_), Class::And(preds)) => any(s, &preds, &mut by_clause),
        (Class::Atom(clause), Class::Atom(pred)) => refuted_simple(s, pred, clause, weak),
    }
}

/// `predicate_classify`. A short list of values is an `OR` or an `AND` of a comparison with each one.
fn classify<'a>(s: &mut Session, term: Term<'a>) -> SqlResult<Class<'a>> {
    let borrowed = |list: &'a [Node]| list.iter().map(Cow::Borrowed).collect();
    let node = match term {
        Term::All(list) => return Ok(Class::And(borrowed(list))),
        Term::One(Node::List(list)) => return Ok(Class::And(borrowed(list))),
        Term::One(node) => node,
    };
    if let Some(args) = args_of(node, BoolExprType::AndExpr) {
        return Ok(Class::And(borrowed(args)));
    }
    if let Some(args) = args_of(node, BoolExprType::OrExpr) {
        return Ok(Class::Or(borrowed(args)));
    }
    if let Node::ScalarArrayOpExpr(e) = node
        && let Some(values) = values_of(s, e)?
    {
        let one = |value: Node| {
            let args = vec![e.args.first().cloned().unwrap_or_default(), value];
            Cow::Owned(operator(e.opno, e.opfuncid, e.inputcollid, args))
        };
        let parts = values.into_iter().map(one).collect();
        return Ok(if e.use_or { Class::Or(parts) } else { Class::And(parts) });
    }
    Ok(Class::Atom(node))
}

fn operator(opno: Oid, opfuncid: Oid, inputcollid: Oid, args: Vec<Node>) -> Node {
    let opresulttype = pg_type::BOOLOID;
    OpExpr { opno, opfuncid, opresulttype, inputcollid, args, location: -1, ..OpExpr::default() }
        .into()
}

/// The values of a list, when it is known and short.
fn values_of(s: &mut Session, e: &ScalarArrayOpExpr) -> SqlResult<Option<Vec<Node>>> {
    match e.args.get(1) {
        Some(Node::Const(list)) => {
            let Some(value) = &list.constvalue else { return Ok(None) };
            if array_len(value.as_bytes()?) > MAX_ARRAY {
                return Ok(None);
            }
            let (list_of, _) = array::take_apart(s, value)?;
            let mut all = Vec::new();
            for value in list_of.values {
                all.push(constant(s, list_of.element, -1, list.constcollid, value)?.into());
            }
            Ok(Some(all))
        }
        Some(Node::ArrayExpr(list)) if !list.multidims && list.elements.len() <= MAX_ARRAY => {
            Ok(Some(list.elements.clone()))
        }
        _ => Ok(None),
    }
}

/// `predicate_implied_by_simple_clause`.
fn implied_simple(s: &mut Session, pred: &Node, clause: &Node, weak: bool) -> SqlResult<bool> {
    s.check()?;
    if pred == clause {
        return Ok(true);
    }
    // `x = true` is `x`, and `x = false` is `NOT x`.
    if let Node::OpExpr(e) = clause
        && e.opno == BOOLEAN_EQUAL
        && let [left, Node::Const(right)] = &e.args[..]
        && let Some(value) = &right.constvalue
    {
        let negated = args_of(pred, BoolExprType::NotExpr).and_then(<[Node]>::first);
        let same = if value.as_bool()? { Some(pred) } else { negated };
        if same == Some(left) {
            return Ok(true);
        }
    }
    if let Node::NullTest(test) = pred
        && test.nulltesttype == NullTestType::IsNotNull
        && !weak
        && !test.argisrow
        && is_strict_for(s, clause, test.arg.as_ref(), true)?
    {
        return Ok(true);
    }
    prove(s, pred, clause, Proof { refutes: false, weak })
}

/// `predicate_refuted_by_simple_clause`.
fn refuted_simple(s: &mut Session, pred: &Node, clause: &Node, weak: bool) -> SqlResult<bool> {
    s.check()?;
    // Nothing refutes itself.
    if std::ptr::eq(pred, clause) {
        return Ok(false);
    }
    let opposite = |a: &NullTest, b: &Node| match b {
        Node::NullTest(b) => {
            Some(!b.argisrow && b.nulltesttype != a.nulltesttype && a.arg == b.arg)
        }
        _ => None,
    };
    if let Node::NullTest(test) = clause {
        if test.argisrow {
            return Ok(false);
        }
        if test.nulltesttype == NullTestType::IsNull {
            return Ok(match opposite(test, pred) {
                Some(true) => true,
                Some(false) if matches!(pred, Node::NullTest(p) if p.argisrow) => false,
                _ => weak && is_strict_for(s, pred, test.arg.as_ref(), true)?,
            });
        }
    }
    if let Node::NullTest(test) = pred {
        if test.argisrow || test.nulltesttype == NullTestType::IsNotNull {
            return Ok(false);
        }
        return match opposite(test, clause) {
            Some(true) => Ok(true),
            _ => is_strict_for(s, clause, test.arg.as_ref(), true),
        };
    }
    prove(s, pred, clause, Proof { refutes: true, weak })
}

/// `extract_not_arg`: what a condition says that is not true.
fn not_arg(node: &Node) -> Option<&Node> {
    match node {
        Node::BooleanTest(e)
            if matches!(
                e.booltesttype,
                BoolTestType::IsNotTrue | BoolTestType::IsFalse | BoolTestType::IsUnknown
            ) =>
        {
            e.arg.as_ref()
        }
        _ => args_of(node, BoolExprType::NotExpr).and_then(<[Node]>::first),
    }
}

/// `extract_strong_not_arg`: what a condition says that is false.
fn strong_not_arg(node: &Node) -> Option<&Node> {
    match node {
        Node::BooleanTest(e) if e.booltesttype == BoolTestType::IsFalse => e.arg.as_ref(),
        _ => args_of(node, BoolExprType::NotExpr).and_then(<[Node]>::first),
    }
}

/// `clause_is_strict_for`: whether a condition is null when an expression is, or false with `allow_false`.
fn is_strict_for(
    s: &mut Session,
    clause: &Node,
    of: Option<&Node>,
    allow_false: bool,
) -> SqlResult<bool> {
    s.check_stack()?;
    let inside = |node: &'_ Node| match node {
        Node::RelabelType(e) => e.arg.clone().map(Cow::Owned),
        _ => None,
    };
    let Some(of) = of else { return Ok(false) };
    let clause = inside(clause).unwrap_or(Cow::Borrowed(clause));
    let of = inside(of).unwrap_or(Cow::Borrowed(of));
    if clause == of {
        return Ok(true);
    }
    let below = |s: &mut Session, node: Option<&Node>| match node {
        Some(node) => is_strict_for(s, node, Some(&of), false),
        None => Ok(false),
    };
    let args = match &*clause {
        Node::OpExpr(e) if op_strict(s, e.opno)? => &e.args,
        Node::FuncExpr(e) if func_strict(s, e.funcid)? => &e.args,
        Node::CoerceViaIO(e) => return below(s, e.arg.as_ref()),
        Node::ArrayCoerceExpr(e) => return below(s, e.arg.as_ref()),
        Node::ConvertRowtypeExpr(e) => return below(s, e.arg.as_ref()),
        Node::CoerceToDomain(e) => return below(s, e.arg.as_ref()),
        Node::ScalarArrayOpExpr(e) => {
            let list = e.args.get(1);
            if below(s, e.args.first())? && op_strict(s, e.opno)? {
                // With an empty list it is false or true whatever the value.
                let known = match list {
                    Some(Node::Const(c)) => match &c.constvalue {
                        Some(value) => array_len(value.as_bytes()?) > 0,
                        None => true,
                    },
                    Some(Node::ArrayExpr(a)) => !a.multidims && !a.elements.is_empty(),
                    _ => false,
                };
                if known || (allow_false && e.use_or) {
                    return Ok(true);
                }
            }
            return below(s, list);
        }
        Node::Const(c) => return Ok(c.constvalue.is_none()),
        _ => return Ok(false),
    };
    for arg in args {
        if below(s, Some(arg))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The operators of a predicate and of a condition, as if each one had its constant on the right.
struct Pair<'a> {
    pred: Oid,
    clause: Oid,
    /// The two constants; `None` when what they compare is the same.
    constants: Option<(&'a Const, &'a Const)>,
}

/// `operator_predicate_proof`, as far as which operators it has to look at.
fn pair_of<'a>(
    s: &mut Session,
    pred: &'a OpExpr,
    clause: &'a OpExpr,
) -> SqlResult<Option<Pair<'a>>> {
    let ([p_left, p_right], [c_left, c_right]) = (&pred.args[..], &clause.args[..]) else {
        return Ok(None);
    };
    // Which operators have to be turned around, and what is left to compare.
    let (turn_pred, turn_clause, rest) = if p_left == c_left {
        (false, false, (p_right != c_right).then_some((p_right, c_right)))
    } else if p_right == c_right {
        (true, true, Some((p_left, c_left)))
    } else if p_left == c_right {
        match p_right == c_left {
            true => (true, false, None),
            false => (false, true, Some((p_right, c_left))),
        }
    } else if p_right == c_left {
        (true, false, Some((p_left, c_right)))
    } else {
        return Ok(None);
    };
    let constants = match rest {
        None => None,
        Some((Node::Const(pred), Node::Const(clause))) => Some((&**pred, &**clause)),
        Some(_) => return Ok(None),
    };
    let turned =
        |s: &mut Session, op: Oid, turn: bool| if turn { commutator(s, op) } else { Ok(op) };
    let (pred, clause) = (turned(s, pred.opno, turn_pred)?, turned(s, clause.opno, turn_clause)?);
    Ok((pred.is_valid() && clause.is_valid()).then_some(Pair { pred, clause, constants }))
}

/// `operator_predicate_proof`: from two operators of a family over the same expression.
fn prove(s: &mut Session, pred: &Node, clause: &Node, how: Proof) -> SqlResult<bool> {
    let (Node::OpExpr(pred), Node::OpExpr(clause)) = (pred, clause) else { return Ok(false) };
    if pred.inputcollid != clause.inputcollid {
        return Ok(false);
    }
    let Some(pair) = pair_of(s, pred, clause)? else { return Ok(false) };
    let Some((pred_const, clause_const)) = pair.constants else {
        // `operator_same_subexprs_proof`.
        let same = if how.refutes { negator(s, pair.pred)? } else { pair.pred };
        return Ok(same == pair.clause || lookup(s, &pair, how.refutes)?.0);
    };
    if clause_const.constvalue.is_none() {
        // The condition is never true, so that it proves whatever it is asked, unless null counts.
        if !op_strict(s, pair.clause)? {
            return Ok(false);
        }
        let counts = how.weak && !how.refutes;
        return Ok(!counts || (pred_const.constvalue.is_none() && op_strict(s, pair.pred)?));
    }
    if pred_const.constvalue.is_none() {
        return Ok(how.weak && op_strict(s, pair.pred)?);
    }
    let test = lookup(s, &pair, how.refutes)?.1;
    if !test.is_valid() {
        return Ok(false);
    }
    let args = vec![pred_const.clone().into(), clause_const.clone().into()];
    let test = operator(test, Oid::INVALID, pred.inputcollid, args);
    let found = evaluate_expr(s, test, pg_type::BOOLOID, -1, Oid::INVALID)?;
    let Node::Const(found) = found else { return Ok(false) };
    found.constvalue.map_or(Ok(false), |value| value.as_bool())
}

/// The meaning of an operator in a family that orders: `OpIndexInterpretation`.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct Meaning {
    pub family: Oid,
    pub strategy: i16,
    pub left: Oid,
    pub right: Oid,
}

/// `get_op_index_interpretation`.
pub fn meanings(s: &mut Session, op: Oid) -> SqlResult<Vec<Meaning>> {
    let of = |s: &mut Session, op: Oid| -> SqlResult<Vec<Meaning>> {
        let members = members_of(s, op)?.into_iter();
        let ordered = members.filter(|m| AmRoutine::of(m.method).is_some_and(|am| am.can_order));
        Ok(ordered
            .map(|m| Meaning {
                family: m.family,
                strategy: m.strategy,
                left: m.left,
                right: m.right,
            })
            .collect())
    };
    let found = of(s, op)?;
    if !found.is_empty() {
        return Ok(found);
    }
    // The opposite of an `=` is a `<>`.
    let opposite = negator(s, op)?;
    if !opposite.is_valid() {
        return Ok(found);
    }
    let equal = of(s, opposite)?.into_iter().filter(|m| m.strategy == EQUAL);
    Ok(equal.map(|m| Meaning { strategy: NOT_EQUAL, ..m }).collect())
}

/// `lookup_proof_cache`: whether an operator proves the other over the same values, and the operator between two constants that
/// would prove it. The rows of the catalogs it reads are in their cache.
fn lookup(s: &mut Session, pair: &Pair<'_>, refutes: bool) -> SqlResult<(bool, Oid)> {
    let mut same = false;
    let mut test = Oid::INVALID;
    let of_clause = meanings(s, pair.clause)?;
    let of_pred = if of_clause.is_empty() { Vec::new() } else { meanings(s, pair.pred)? };
    let (known, when) = if refutes { (&REFUTES, &REFUTES_WHEN) } else { (&IMPLIES, &IMPLIES_WHEN) };
    'found: for pred in &of_pred {
        for clause in of_clause.iter().filter(|c| c.family == pred.family) {
            let place = (clause.strategy as usize - 1, pred.strategy as usize - 1);
            same |= known[place.0][place.1];
            let strategy = when[place.0][place.1];
            if strategy == 0 {
                continue;
            }
            let equal = strategy == NOT_EQUAL;
            let wanted = if equal { EQUAL } else { strategy };
            let op = opfamily_member(s, pred.family, pred.right, clause.right, wanted)?;
            let op = if equal && op.is_valid() { negator(s, op)? } else { op };
            if op.is_valid() && is_immutable(s, op)? {
                test = op;
                break 'found;
            }
        }
    }
    Ok((same && is_immutable(s, pair.clause)?, test))
}

fn is_immutable(s: &mut Session, op: Oid) -> SqlResult<bool> {
    let function = opcode(s, op)?;
    Ok(func_volatile(s, function)? == pg_proc::PROVOLATILE_IMMUTABLE)
}
