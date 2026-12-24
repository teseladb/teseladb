//! Translated from the functions of `A_Expr` of parser/parse_expr.c of the reference (see NOTICE): the operators and the
//! constructs that are written with them.

use teseladb_rel_catalog::lsyscache::{
    OpIndexInterpretation, format_type_be, get_array_type, get_op_index_interpretation,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    A_Expr, A_Expr_Kind, ArrayExpr, BoolExpr, BoolExprType, CompareType, DistinctExpr, Node,
    NullIfExpr, NullTest, NullTestType, OpExpr, RowCompareExpr, SubLink, SubLinkType,
};

use super::{needed, part, parts, recurse};
use crate::analyze::build::{bool_const, returns_set};
use crate::analyze::coerce::{
    coerce_to_boolean, coerce_to_common_type, find_common_type, verify_common_type,
};
use crate::analyze::oper::{make_array_operator, make_operator};
use crate::analyze::state::ParseState;
use crate::analyze::walk::contain_vars_of_level;

/// `AND`, `OR` or `NOT` of some conditions.
fn bool_expr(boolop: BoolExprType, args: Vec<Node>, location: i32) -> Node {
    BoolExpr { boolop, args, location }.into()
}

pub(super) fn transform_operator(
    s: &mut Session,
    p: &mut ParseState<'_>,
    a: A_Expr,
) -> SqlResult<Node> {
    use A_Expr_Kind::*;
    match a.kind {
        AexprOp | AexprLike | AexprIlike | AexprSimilar => plain(s, p, a),
        AexprOpAny | AexprOpAll => {
            let left = part(s, p, a.lexpr)?;
            let right = part(s, p, a.rexpr)?;
            make_array_operator(s, p, &a.name, a.kind == AexprOpAny, (left, right), a.location)
        }
        AexprDistinct | AexprNotDistinct => distinct(s, p, a),
        AexprNullif => null_if(s, p, a),
        AexprIn => is_in(s, p, a),
        AexprBetween | AexprNotBetween | AexprBetweenSym | AexprNotBetweenSym => between(s, p, a),
    }
}

fn is_null_literal(node: Option<&Node>) -> bool {
    matches!(node, Some(Node::A_Const(literal)) if literal.isnull)
}

fn plain(s: &mut Session, p: &mut ParseState<'_>, a: A_Expr) -> SqlResult<Node> {
    let location = a.location;
    let is_equal = matches!(&a.name[..], [name] if name.as_string() == Some("="));
    let left_null = is_null_literal(a.lexpr.as_ref());
    if is_equal
        && (left_null || is_null_literal(a.rexpr.as_ref()))
        && !matches!(a.lexpr, Some(Node::CaseTestExpr(_)))
        && !matches!(a.rexpr, Some(Node::CaseTestExpr(_)))
        && s.guc.on("transform_null_equals", false)
    {
        let arg = if left_null { a.rexpr } else { a.lexpr };
        let nulltesttype = NullTestType::IsNull;
        return recurse(s, p, NullTest { arg, nulltesttype, argisrow: false, location }.into());
    }
    match (a.lexpr, a.rexpr) {
        (left @ Some(Node::RowExpr(_)), Some(Node::SubLink(link)))
            if link.sub_link_type == SubLinkType::ExprSublink =>
        {
            let link = SubLink {
                sub_link_type: SubLinkType::RowcompareSublink,
                testexpr: left,
                oper_name: a.name,
                location,
                ..*link
            };
            recurse(s, p, link.into())
        }
        (Some(left @ Node::RowExpr(_)), Some(right @ Node::RowExpr(_))) => {
            let (left, right) = (recurse(s, p, left)?, recurse(s, p, right)?);
            match (left, right) {
                (Node::RowExpr(left), Node::RowExpr(right)) => {
                    make_row_comparison(s, p, &a.name, left.args, right.args, location)
                }
                _ => Err(SqlError::internal("a row is not one after its analysis")),
            }
        }
        (left, right) => {
            let before = p.top.last_set;
            let left = left.map(|left| recurse(s, p, left)).transpose()?;
            let right = right.map(|right| recurse(s, p, right)).transpose()?;
            make_operator(s, p, &a.name, left, right, before, location)
        }
    }
}

fn distinct(s: &mut Session, p: &mut ParseState<'_>, a: A_Expr) -> SqlResult<Node> {
    let location = a.location;
    let negated = a.kind == A_Expr_Kind::AexprNotDistinct;
    let against_null = match (is_null_literal(a.rexpr.as_ref()), is_null_literal(a.lexpr.as_ref()))
    {
        (true, _) => Some(a.lexpr.clone()),
        (_, true) => Some(a.rexpr.clone()),
        _ => None,
    };
    if let Some(arg) = against_null {
        let nulltesttype = if negated { NullTestType::IsNull } else { NullTestType::IsNotNull };
        let arg = Some(part(s, p, arg)?);
        // It is not a test of the fields of a row.
        return Ok(NullTest { arg, nulltesttype, argisrow: false, location }.into());
    }
    let left = part(s, p, a.lexpr)?;
    let right = part(s, p, a.rexpr)?;
    let result = match (left, right) {
        (Node::RowExpr(left), Node::RowExpr(right)) => {
            if left.args.len() != right.args.len() {
                return Err(unequal(p, location));
            }
            let mut result: Option<Node> = None;
            for (left, right) in left.args.into_iter().zip(right.args) {
                let one = distinct_operator(s, p, &a.name, left, right, location)?;
                result = Some(match result {
                    None => one,
                    Some(result) => bool_expr(BoolExprType::OrExpr, vec![result, one], location),
                });
            }
            // Two rows without columns are the same.
            result.unwrap_or_else(|| bool_const(false).into())
        }
        (left, right) => distinct_operator(s, p, &a.name, left, right, location)?,
    };
    Ok(if negated { bool_expr(BoolExprType::NotExpr, vec![result], location) } else { result })
}

fn unequal(p: &ParseState<'_>, location: i32) -> SqlError {
    p.error(states::SYNTAX_ERROR, "unequal number of entries in row expressions", location)
}

/// The operator of equality of a construct, which has to give one boolean.
fn equality(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    (left, right): (Node, Node),
    construct: &str,
    location: i32,
) -> SqlResult<OpExpr> {
    let before = p.top.last_set;
    let made = make_operator(s, p, name, Some(left), Some(right), before, location)?;
    let Node::OpExpr(made) = made else {
        return Err(SqlError::internal("an operator is not one after its analysis"));
    };
    let wrong = |message: String| Err(p.error(states::DATATYPE_MISMATCH, message, location));
    if made.opresulttype != t::BOOLOID {
        return wrong(format!("{construct} requires = operator to yield boolean"));
    }
    if made.opretset {
        return wrong(format!("{construct} must not return a set"));
    }
    Ok(*made)
}

/// `left IS DISTINCT FROM right`, with the operator of equality.
pub fn distinct_operator(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    left: Node,
    right: Node,
    location: i32,
) -> SqlResult<Node> {
    let o = equality(s, p, name, (left, right), "IS DISTINCT FROM", location)?;
    Ok(DistinctExpr {
        opno: o.opno,
        opfuncid: o.opfuncid,
        opresulttype: o.opresulttype,
        opretset: o.opretset,
        opcollid: o.opcollid,
        inputcollid: o.inputcollid,
        args: o.args,
        location: o.location,
    }
    .into())
}

fn null_if(s: &mut Session, p: &mut ParseState<'_>, a: A_Expr) -> SqlResult<Node> {
    let left = part(s, p, a.lexpr)?;
    let right = part(s, p, a.rexpr)?;
    let o = equality(s, p, &a.name, (left, right), "NULLIF", a.location)?;
    // It gives the first of the two.
    let first = o.args.first().ok_or_else(|| SqlError::internal("NULLIF lacks its value"))?;
    Ok(NullIfExpr {
        opno: o.opno,
        opfuncid: o.opfuncid,
        opresulttype: expr_type(s, first)?,
        opretset: o.opretset,
        opcollid: o.opcollid,
        inputcollid: o.inputcollid,
        args: o.args,
        location: o.location,
    }
    .into())
}

/// `value IN (…)` is a comparison with an array of the values that are not columns, and one with each of the others.
fn is_in(s: &mut Session, p: &mut ParseState<'_>, a: A_Expr) -> SqlResult<Node> {
    let location = a.location;
    let use_or = a.name.first().and_then(Node::as_string) != Some("<>");
    let left = part(s, p, a.lexpr)?;
    let Some(Node::List(list)) = a.rexpr else {
        return Err(SqlError::internal("IN lacks its list"));
    };
    let mut rest = parts(s, p, list)?;
    let is_column: Vec<bool> = rest.iter().map(|e| contain_vars_of_level(e, 0)).collect();
    let mut result: Option<Node> = None;
    if is_column.iter().filter(|c| !**c).count() > 1 {
        let mut all = vec![left.clone()];
        let constants = rest.iter().zip(&is_column).filter(|(_, c)| !**c);
        all.extend(constants.map(|(e, _)| e.clone()));
        let mut common = find_common_type(s, &all)?;
        if let Some(oid) = common
            && !verify_common_type(s, oid, &all)?
        {
            common = None;
        }
        let array_typeid = match common {
            Some(oid) if oid != t::RECORDOID => get_array_type(s, oid)?,
            _ => teseladb_rel_core::Oid::INVALID,
        };
        if let Some(element_typeid) = common.filter(|_| array_typeid.is_valid()) {
            let mut elements = Vec::with_capacity(all.len() - 1);
            for value in all.drain(1..) {
                elements.push(coerce_to_common_type(s, p, value, element_typeid, "IN")?);
            }
            let whole = !is_column.contains(&true);
            let array = ArrayExpr {
                array_typeid,
                element_typeid,
                elements,
                location: -1,
                list_start: if whole { a.rexpr_list_start } else { -1 },
                list_end: if whole { a.rexpr_list_end } else { -1 },
                ..ArrayExpr::default()
            };
            let sides = (left.clone(), array.into());
            result = Some(make_array_operator(s, p, &a.name, use_or, sides, location)?);
            let columns = rest.into_iter().zip(is_column).filter(|(_, c)| *c);
            rest = columns.map(|(e, _)| e).collect();
        }
    }
    for right in rest {
        let one = match (&left, right) {
            (Node::RowExpr(left), Node::RowExpr(right)) => {
                make_row_comparison(s, p, &a.name, left.args.clone(), right.args, location)?
            }
            (left, right) => {
                let before = p.top.last_set;
                let left = Some(left.clone());
                make_operator(s, p, &a.name, left, Some(right), before, location)?
            }
        };
        let one = coerce_to_boolean(s, p, one, "IN")?;
        let op = if use_or { BoolExprType::OrExpr } else { BoolExprType::AndExpr };
        result = Some(match result {
            None => one,
            Some(result) => bool_expr(op, vec![result, one], location),
        });
    }
    needed(result)
}

/// `BETWEEN` is written again with the comparisons it stands for.
fn between(s: &mut Session, p: &mut ParseState<'_>, a: A_Expr) -> SqlResult<Node> {
    let location = a.location;
    let value = needed(a.lexpr)?;
    let mut bounds = match a.rexpr {
        Some(Node::List(list)) => list.into_iter(),
        _ => Vec::new().into_iter(),
    };
    let (low, high) = (needed(bounds.next())?, needed(bounds.next())?);
    let compare = |name: &str, bound: &Node| -> Node {
        A_Expr {
            kind: A_Expr_Kind::AexprOp,
            name: vec![Node::string(name)],
            lexpr: Some(value.clone()),
            rexpr: Some(bound.clone()),
            location,
            ..A_Expr::default()
        }
        .into()
    };
    let inside = |low: &Node, high: &Node| {
        let args = vec![compare(">=", low), compare("<=", high)];
        bool_expr(BoolExprType::AndExpr, args, location)
    };
    let outside = |low: &Node, high: &Node| {
        let args = vec![compare("<", low), compare(">", high)];
        bool_expr(BoolExprType::OrExpr, args, location)
    };
    let written = match a.kind {
        A_Expr_Kind::AexprBetween => inside(&low, &high),
        A_Expr_Kind::AexprNotBetween => outside(&low, &high),
        A_Expr_Kind::AexprBetweenSym => {
            let args = vec![inside(&low, &high), inside(&high, &low)];
            bool_expr(BoolExprType::OrExpr, args, location)
        }
        _ => {
            let args = vec![outside(&low, &high), outside(&high, &low)];
            bool_expr(BoolExprType::AndExpr, args, location)
        }
    };
    recurse(s, p, written)
}

/// The comparison of two rows, field by field: `=` and `<>` are of all of them, and the others of the first that differs.
pub fn make_row_comparison(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    left: Vec<Node>,
    right: Vec<Node>,
    location: i32,
) -> SqlResult<Node> {
    if left.len() != right.len() {
        return Err(unequal(p, location));
    }
    if left.is_empty() {
        let message = "cannot compare rows of zero length";
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
    }
    let mut made: Vec<OpExpr> = Vec::with_capacity(left.len());
    for (left, right) in left.into_iter().zip(right) {
        let before = p.top.last_set;
        let one = make_operator(s, p, name, Some(left), Some(right), before, location)?;
        let is_set = returns_set(&one);
        let Node::OpExpr(one) = one else {
            return Err(SqlError::internal("an operator is not one after its analysis"));
        };
        let wrong = |message| Err(p.error(states::DATATYPE_MISMATCH, message, location));
        if one.opresulttype != t::BOOLOID {
            let of = format_type_be(s, one.opresulttype)?;
            return wrong(format!(
                "row comparison operator must yield type boolean, not type {of}"
            ));
        }
        if is_set {
            return wrong("row comparison operator must not return a set".to_owned());
        }
        made.push(*one);
    }
    if made.len() == 1 {
        return needed(made.pop().map(Node::from));
    }
    let mut meanings: Vec<Vec<OpIndexInterpretation>> = Vec::with_capacity(made.len());
    for one in &made {
        meanings.push(get_op_index_interpretation(s, one.opno)?);
    }
    // The comparison all of them make, the first in the order of the strategies.
    let shared = |c: CompareType| meanings.iter().all(|m| m.iter().any(|i| i.compare == c));
    let candidates = meanings.first().map(|m| m.iter().map(|i| i.compare)).into_iter().flatten();
    let compare = candidates.filter(|c| shared(*c)).min_by_key(|c| *c as i32);
    let Some(cmptype) = compare else {
        let name = name.last().and_then(Node::as_string).unwrap_or_default();
        let message =
            format!("could not determine interpretation of row comparison operator {name}");
        return Err(p
            .error(states::FEATURE_NOT_SUPPORTED, message, location)
            .hint("Row comparison operators must be associated with btree operator families."));
    };
    let joined = match cmptype {
        CompareType::CompareEq => Some(BoolExprType::AndExpr),
        CompareType::CompareNe => Some(BoolExprType::OrExpr),
        _ => None,
    };
    if let Some(op) = joined {
        return Ok(bool_expr(op, made.into_iter().map(Node::from).collect(), location));
    }
    let family = |m: &Vec<OpIndexInterpretation>| {
        let found = m.iter().find(|i| i.compare == cmptype);
        Node::OidItem(found.map(|i| i.family).unwrap_or_default())
    };
    let opfamilies = meanings.iter().map(family).collect();
    let mut row = RowCompareExpr { cmptype, opfamilies, ..RowCompareExpr::default() };
    for one in made {
        row.opnos.push(Node::OidItem(one.opno));
        let mut args = one.args.into_iter();
        row.largs.push(needed(args.next())?);
        row.rargs.push(needed(args.next())?);
    }
    Ok(row.into())
}
