//! What a condition says of a column of the key of a partitioned table: `match_clause_to_partition_key`.

use teseladb_rel_core::ids::{pg_operator, pg_opfamily, pg_proc};
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::partition::{PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST};
use teseladb_rel_nodes::{
    BoolExprType, BoolTestType, BooleanTest, Node, NullTest, NullTestType, OpExpr,
    ScalarArrayOpExpr,
};

use super::super::catalog::{commutator, func_volatile, negator, op_strict, opcode};
use super::super::clauses::{contain_subplans, contain_volatile_functions};
use super::super::make::{args_of, bool_const, constant, or_clause};
use super::super::opfamily::{EQUAL, place_in_family};
use super::super::placeholder::strip_noop;
use super::super::typcache::opfamily_proc;
use super::super::var::contain_var_clause;
use super::params_of;
use super::steps::{Generator, KeyClause, Target};
use crate::prep::qual::negate_clause;

/// The support functions that compare two values and that hash one with a seed.
const COMPARE: i16 = 1;
const HASH_EXTENDED: i16 = 2;

/// `PartClauseMatchStatus`, with what was found.
pub(super) enum Match {
    /// It says nothing of the column.
    No,
    /// It is of the column but it cannot be used.
    Unsupported,
    Clause(KeyClause),
    IsNull,
    IsNotNull,
    Steps(Vec<i32>),
    /// It never holds.
    Contradiction,
}

/// What a condition says of a boolean column of a key.
pub enum Boolean {
    /// Nothing, or the column is not boolean.
    No,
    #[allow(missing_docs)]
    Unsupported,
    /// That it is this value, or that it is not.
    Is(bool),
    #[allow(missing_docs)]
    IsNot(bool),
    #[allow(missing_docs)]
    IsNull,
    #[allow(missing_docs)]
    IsNotNull,
}

/// An operand without what does not change its value.
fn bare(node: Option<&Node>) -> SqlResult<Node> {
    let mut node = node.cloned().unwrap_or_default();
    strip_noop(&mut node)?;
    while let Node::RelabelType(e) = &mut node {
        node = e.arg.take().unwrap_or_default();
    }
    Ok(node)
}

/// `match_boolean_partition_clause`.
pub fn match_boolean(
    s: &mut Session,
    family: Oid,
    clause: &Node,
    key: &Node,
) -> SqlResult<Boolean> {
    if family != pg_opfamily::BOOL_BTREE_FAM_OID && family != pg_opfamily::BOOL_HASH_FAM_OID {
        return Ok(Boolean::Unsupported);
    }
    if let Node::BooleanTest(test) = clause {
        if bare(test.arg.as_ref())? != *key {
            return Ok(Boolean::No);
        }
        return Ok(match test.booltesttype {
            BoolTestType::IsTrue => Boolean::Is(true),
            BoolTestType::IsNotTrue => Boolean::IsNot(true),
            BoolTestType::IsFalse => Boolean::Is(false),
            BoolTestType::IsNotFalse => Boolean::IsNot(false),
            BoolTestType::IsUnknown => Boolean::IsNull,
            BoolTestType::IsNotUnknown => Boolean::IsNotNull,
        });
    }
    let not = args_of(clause, BoolExprType::NotExpr);
    let inner = bare(Some(not.and_then(<[Node]>::first).unwrap_or(clause)))?;
    if inner == *key {
        return Ok(Boolean::Is(not.is_none()));
    }
    if negate_clause(s, inner)? == *key {
        return Ok(Boolean::Is(not.is_some()));
    }
    Ok(Boolean::No)
}

/// `match_clause_to_partition_key`.
pub(super) fn match_clause(
    of: &mut Generator<'_>,
    clause: &Node,
    keyno: usize,
) -> SqlResult<Match> {
    let part = of.part;
    let key = &part.exprs[keyno];
    let otherwise = match match_boolean(of.s, part.key.columns[keyno].family, clause, key)? {
        Boolean::Is(value) => {
            return Ok(Match::Clause(KeyClause {
                keyno,
                opno: Oid(pg_operator::BOOLEAN_EQUAL_OPERATOR as u32),
                is_ne: false,
                expr: bool_const(Some(value)),
                cmpfn: part.key.support[keyno].function.oid,
                strategy: 0,
            }));
        }
        Boolean::IsNot(value) => return not_that_value(of, clause, key, value),
        Boolean::IsNull => return Ok(Match::IsNull),
        Boolean::IsNotNull => return Ok(Match::IsNotNull),
        Boolean::Unsupported => Match::Unsupported,
        Boolean::No => Match::No,
    };
    match clause {
        Node::OpExpr(op) if op.args.len() == 2 => match_operator(of, op, keyno),
        Node::ScalarArrayOpExpr(op) => match_array(of, op, keyno),
        Node::NullTest(test) if bare(test.arg.as_ref())? != *key => Ok(Match::No),
        Node::NullTest(test) if test.nulltesttype == NullTestType::IsNull => Ok(Match::IsNull),
        Node::NullTest(_) => Ok(Match::IsNotNull),
        _ => Ok(otherwise),
    }
}

/// `IS NOT TRUE` is `IS FALSE OR IS NULL`, and the same the other way.
fn not_that_value(
    of: &mut Generator<'_>,
    clause: &Node,
    key: &Node,
    value: bool,
) -> SqlResult<Match> {
    let Node::BooleanTest(test) = clause else { return Ok(Match::Unsupported) };
    let booltesttype = if value { BoolTestType::IsFalse } else { BoolTestType::IsTrue };
    let other = BooleanTest { booltesttype, ..(**test).clone() };
    let null = NullTest {
        arg: Some(key.clone()),
        nulltesttype: NullTestType::IsNull,
        argisrow: false,
        location: -1,
    };
    steps_of(of, &[or_clause(vec![other.into(), null.into()])])
}

fn steps_of(of: &mut Generator<'_>, clauses: &[Node]) -> SqlResult<Match> {
    Ok(match of.conditions(clauses)? {
        None => Match::Contradiction,
        Some(steps) if steps.is_empty() => Match::Unsupported,
        Some(steps) => Match::Steps(steps),
    })
}

/// Whether who runs the steps can work out a value. What it needs is noted.
fn is_available(of: &mut Generator<'_>, value: &Node, takes_subplans: bool) -> SqlResult<bool> {
    if matches!(value, Node::Const(_)) {
        return Ok(true);
    }
    if of.target == Target::Planner
        || contain_var_clause(value)?
        || contain_volatile_functions(of.s, value)?
    {
        return Ok(false);
    }
    if !params_of(std::slice::from_ref(value))?.is_empty() {
        of.exec_param = true;
        return Ok(of.target == Target::Exec);
    }
    if takes_subplans && contain_subplans(value)? {
        return Ok(of.target == Target::Exec);
    }
    of.mutable = true;
    Ok(true)
}

/// Whether who runs the steps can use an operator. One that can change its result is not for the planner.
fn is_usable(of: &mut Generator<'_>, op: Oid) -> SqlResult<bool> {
    let function = opcode(of.s, op)?;
    if func_volatile(of.s, function)? != pg_proc::PROVOLATILE_IMMUTABLE {
        of.mutable = true;
        return Ok(of.target != Target::Planner);
    }
    Ok(true)
}

fn same_collation(of: &Generator<'_>, keyno: usize, given: Oid) -> bool {
    let ours = of.part.key.columns[keyno].collation;
    !ours.is_valid() || ours == given
}

fn match_operator(of: &mut Generator<'_>, op: &OpExpr, keyno: usize) -> SqlResult<Match> {
    let part = of.part;
    let (key, column) = (&part.exprs[keyno], &part.key.columns[keyno]);
    let (left, right) = (bare(op.args.first())?, bare(op.args.get(1))?);
    let mut opno = op.opno;
    let expr = if left == *key {
        right
    } else if right == *key {
        opno = commutator(of.s, opno)?;
        if !opno.is_valid() {
            return Ok(Match::Unsupported);
        }
        left
    } else {
        return Ok(Match::No);
    };
    if !same_collation(of, keyno, op.inputcollid) {
        return Ok(Match::No);
    }
    let mut is_ne = false;
    let place = match place_in_family(of.s, opno, column.family, false)? {
        Some(place) => place,
        None if part.key.strategy != PARTITION_STRATEGY_LIST => return Ok(Match::Unsupported),
        // A list of values can also tell where the rows with another value are.
        None => {
            is_ne = true;
            let equal = negator(of.s, opno)?;
            match place_in_family(of.s, equal, column.family, false)? {
                Some(place) if place.strategy == EQUAL => place,
                _ => return Ok(Match::No),
            }
        }
    };
    if !op_strict(of.s, opno)? || !is_available(of, &expr, true)? || !is_usable(of, opno)? {
        return Ok(Match::Unsupported);
    }
    let cmpfn = if place.right == column.input_type {
        part.key.support[keyno].function.oid
    } else if part.key.strategy == PARTITION_STRATEGY_HASH {
        opfamily_proc(of.s, column.family, place.right, place.right, HASH_EXTENDED)?
    } else {
        opfamily_proc(of.s, column.family, column.input_type, place.right, COMPARE)?
    };
    if !cmpfn.is_valid() {
        return Ok(Match::No);
    }
    let strategy = if is_ne { EQUAL } else { place.strategy };
    Ok(Match::Clause(KeyClause { keyno, opno, is_ne, expr, cmpfn, strategy }))
}

fn match_array(of: &mut Generator<'_>, op: &ScalarArrayOpExpr, keyno: usize) -> SqlResult<Match> {
    let part = of.part;
    let (key, column) = (&part.exprs[keyno], &part.key.columns[keyno]);
    let left = bare(op.args.first())?;
    if left != *key || !same_collation(of, keyno, op.inputcollid) {
        return Ok(Match::No);
    }
    if place_in_family(of.s, op.opno, column.family, false)?.is_none() {
        let equal = match part.key.strategy {
            PARTITION_STRATEGY_LIST => negator(of.s, op.opno)?,
            _ => return Ok(Match::No),
        };
        let place = place_in_family(of.s, equal, column.family, false)?;
        if place.is_none_or(|m| m.strategy != EQUAL) {
            return Ok(Match::No);
        }
    }
    let Some(right) = op.args.get(1) else { return Ok(Match::Unsupported) };
    if !op_strict(of.s, op.opno)? || !is_available(of, right, false)? || !is_usable(of, op.opno)? {
        return Ok(Match::Unsupported);
    }
    let values = match right {
        Node::Const(list) => {
            let Some(value) = &list.constvalue else { return Ok(Match::Contradiction) };
            let (list_of, _) = teseladb_rel_data::array::take_apart(of.s, value)?;
            let mut values = Vec::with_capacity(list_of.values.len());
            for value in list_of.values {
                match value {
                    Some(_) => {
                        let one = constant(of.s, list_of.element, -1, list.constcollid, value)?;
                        values.push(one.into());
                    }
                    None if op.use_or => {}
                    None => return Ok(Match::Contradiction),
                }
            }
            values
        }
        Node::ArrayExpr(list) if !list.multidims => list.elements.clone(),
        _ => return Ok(Match::Unsupported),
    };
    let compare = |value: Node| -> Node {
        OpExpr {
            opno: op.opno,
            opresulttype: teseladb_rel_core::ids::pg_type::BOOLOID,
            inputcollid: op.inputcollid,
            args: vec![left.clone(), value],
            location: -1,
            ..OpExpr::default()
        }
        .into()
    };
    let mut clauses: Vec<Node> = values.into_iter().map(compare).collect();
    if op.use_or && clauses.len() > 1 {
        clauses = vec![or_clause(clauses)];
    }
    steps_of(of, &clauses)
}
