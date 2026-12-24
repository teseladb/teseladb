//! Translated from isSimpleNode, get_simple_binary_op_name and looks_like_function of utils/adt/ruleutils.c of the
//! reference (see NOTICE): which parts of an expression need no parentheses.

use teseladb_rel_core::functions::*;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{BoolExprType, CoercionForm, Node, OpExpr, XmlExprOp};

use super::writer::{PrettyFlags, Writer};

/// The operators whose precedence is known.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Precedence {
    Low,
    High,
}

fn precedence(w: &mut Writer<'_, '_>, op: &OpExpr) -> SqlResult<Option<Precedence>> {
    let [left, right] = &op.args[..] else { return Ok(None) };
    let of = (expr_type(w.s, left)?, expr_type(w.s, right)?);
    let name = w.operator_name(op.opno, of.0, of.1)?;
    Ok(match name.as_str() {
        "+" | "-" => Some(Precedence::Low),
        "*" | "/" | "%" => Some(Precedence::High),
        _ => None,
    })
}

fn is_document(node: &Node) -> bool {
    matches!(node, Node::XmlExpr(xml) if xml.op == XmlExprOp::IsDocument)
}

/// Whether what `parent` is keeps its parts apart on its own: a call or something with a delimiter.
fn delimits(parent: &Node) -> bool {
    match parent {
        // The conversions and what has a syntax of its own can need them.
        Node::FuncExpr(call) => call.funcformat == CoercionForm::CoerceExplicitCall,
        Node::SubscriptingRef(_)
        | Node::ArrayExpr(_)
        | Node::RowExpr(_)
        | Node::CoalesceExpr(_)
        | Node::MinMaxExpr(_)
        | Node::NullIfExpr(_)
        | Node::Aggref(_)
        | Node::GroupingFunc(_)
        | Node::WindowFunc(_)
        | Node::CaseExpr(_) => true,
        Node::XmlExpr(_) => !is_document(parent),
        _ => false,
    }
}

/// `isSimpleNode`: whether a part of `parent` goes without parentheses.
pub(super) fn is_simple(
    w: &mut Writer<'_, '_>,
    node: &Node,
    parent: &Node,
    flags: PrettyFlags,
) -> SqlResult<bool> {
    let through = |w: &mut Writer<'_, '_>, arg: &Option<Node>| match arg {
        Some(arg) => is_simple(w, arg, node, flags),
        None => Ok(false),
    };
    Ok(match node {
        Node::Var(_)
        | Node::Const(_)
        | Node::Param(_)
        | Node::CoerceToDomainValue(_)
        | Node::SetToDefault(_)
        | Node::CurrentOfExpr(_)
        | Node::SubscriptingRef(_)
        | Node::ArrayExpr(_)
        | Node::RowExpr(_)
        | Node::CoalesceExpr(_)
        | Node::MinMaxExpr(_)
        | Node::SQLValueFunction(_)
        | Node::NextValueExpr(_)
        | Node::NullIfExpr(_)
        | Node::Aggref(_)
        | Node::GroupingFunc(_)
        | Node::WindowFunc(_)
        | Node::MergeSupportFunc(_)
        | Node::FuncExpr(_)
        | Node::JsonConstructorExpr(_)
        | Node::JsonExpr(_)
        | Node::CaseExpr(_) => true,
        Node::FieldSelect(_) => !matches!(parent, Node::FieldSelect(_)),
        Node::FieldStore(_) => !matches!(parent, Node::FieldStore(_)),
        Node::CoerceToDomain(c) => return through(w, &c.arg),
        Node::RelabelType(c) => return through(w, &c.arg),
        Node::CoerceViaIO(c) => return through(w, &c.arg),
        Node::ArrayCoerceExpr(c) => return through(w, &c.arg),
        Node::ConvertRowtypeExpr(c) => return through(w, &c.arg),
        Node::ReturningExpr(c) => return through(w, &c.retexpr),
        Node::JsonValueExpr(c) => return through(w, &c.raw_expr),
        Node::OpExpr(op) => match parent {
            Node::OpExpr(over) if flags.paren => {
                let Some(own) = precedence(w, op)? else { return Ok(false) };
                let Some(outer) = precedence(w, over)? else { return Ok(false) };
                match (own, outer) {
                    (Precedence::High, Precedence::Low) => true,
                    (Precedence::Low, Precedence::High) => false,
                    // With the same one they go from left to right.
                    _ => over.args.first().is_some_and(|first| std::ptr::eq(first, node)),
                }
            }
            parent => matches!(parent, Node::BoolExpr(_)) || delimits(parent),
        },
        Node::XmlExpr(_) if !is_document(node) => true,
        Node::XmlExpr(_)
        | Node::SubLink(_)
        | Node::NullTest(_)
        | Node::BooleanTest(_)
        | Node::DistinctExpr(_)
        | Node::JsonIsPredicate(_) => matches!(parent, Node::BoolExpr(_)) || delimits(parent),
        Node::BoolExpr(of) => match parent {
            Node::BoolExpr(over) => {
                flags.paren
                    && match of.boolop {
                        BoolExprType::NotExpr | BoolExprType::AndExpr => {
                            over.boolop != BoolExprType::NotExpr
                        }
                        BoolExprType::OrExpr => over.boolop == BoolExprType::OrExpr,
                    }
            }
            Node::JsonExpr(_) => true,
            parent => delimits(parent),
        },
        _ => false,
    })
}

/// Those that `COERCE_SQL_SYNTAX` writes as an operator.
fn is_infix(function: Oid) -> bool {
    matches!(
        function,
        F_TIMEZONE_INTERVAL_TIMESTAMP
            | F_TIMEZONE_INTERVAL_TIMESTAMPTZ
            | F_TIMEZONE_INTERVAL_TIMETZ
            | F_TIMEZONE_TEXT_TIMESTAMP
            | F_TIMEZONE_TEXT_TIMESTAMPTZ
            | F_TIMEZONE_TEXT_TIMETZ
            | F_TIMEZONE_TIMESTAMP
            | F_TIMEZONE_TIMESTAMPTZ
            | F_TIMEZONE_TIMETZ
            | F_IS_NORMALIZED
    ) || is_overlaps(function)
}

pub(super) fn is_overlaps(function: Oid) -> bool {
    matches!(
        function,
        F_OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_INTERVAL
            | F_OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ
            | F_OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL
            | F_OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ
            | F_OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_INTERVAL
            | F_OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_TIMESTAMP
            | F_OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_INTERVAL
            | F_OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_TIMESTAMP
            | F_OVERLAPS_TIMETZ_TIMETZ_TIMETZ_TIMETZ
            | F_OVERLAPS_TIME_INTERVAL_TIME_INTERVAL
            | F_OVERLAPS_TIME_INTERVAL_TIME_TIME
            | F_OVERLAPS_TIME_TIME_TIME_INTERVAL
            | F_OVERLAPS_TIME_TIME_TIME_TIME
    )
}

/// `looks_like_function`: whether it can go where only a call can.
pub(super) fn looks_like_function(node: &Node) -> bool {
    match node {
        Node::FuncExpr(call) => match call.funcformat {
            CoercionForm::CoerceExplicitCall => true,
            CoercionForm::CoerceSqlSyntax => !is_infix(call.funcid),
            _ => false,
        },
        Node::NullIfExpr(_)
        | Node::CoalesceExpr(_)
        | Node::MinMaxExpr(_)
        | Node::SQLValueFunction(_)
        | Node::JsonExpr(_) => true,
        Node::XmlExpr(_) => !is_document(node),
        _ => false,
    }
}
