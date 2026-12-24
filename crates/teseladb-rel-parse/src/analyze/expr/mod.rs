//! Translated from parser/parse_expr.c of the reference (see NOTICE): from the tree of an expression to one whose names
//! are those of the catalogs and whose parts have a type.

mod case;
mod column;
mod operator;
mod sublink;
mod values;
mod xml;

use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type_and_typmod, get_element_type, type_is_collatable, type_is_rowtype,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    A_Indirection, BoolExpr, BoolExprType, BoolTestType, BooleanTest, CoercionContext,
    CoercionForm, CollateClause, CollateExpr, ColumnRef, CurrentOfExpr, MergeSupportFunc, Node,
    ParamKind, TypeCast, expr_location,
};

use super::agg::transform_grouping_func;
use super::coerce::{Coercion, coerce_to_boolean, coerce_to_target_type};
use super::func::transform_call;
use super::kind::ExprKind;
use super::node::{container_subscripts, make_const};
use super::param::transform_param_ref;
use super::state::ParseState;
use super::type_name::{lookup_collation, typename_type_id_and_mod};

pub(crate) use column::wrong_star;
pub use column::{expand_star, member_of};
pub use operator::{distinct_operator, make_row_comparison};
pub use sublink::{shown_count, subquery_param};

/// The error of a part an expression has to have.
pub(crate) fn needed(node: Option<Node>) -> SqlResult<Node> {
    node.ok_or_else(|| SqlError::internal("an expression lacks a part"))
}

/// The analysis of an expression in a place of the statement.
pub fn transform_expr(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
    kind: ExprKind,
) -> SqlResult<Node> {
    let before = std::mem::replace(&mut p.top.expr_kind, kind);
    let result = recurse(s, p, expr);
    p.top.expr_kind = before;
    result
}

fn part(s: &mut Session, p: &mut ParseState<'_>, expr: Option<Node>) -> SqlResult<Node> {
    recurse(s, p, needed(expr)?)
}

fn parts(s: &mut Session, p: &mut ParseState<'_>, list: Vec<Node>) -> SqlResult<Vec<Node>> {
    list.into_iter().map(|expr| recurse(s, p, expr)).collect()
}

/// The analysis of a part of an expression.
pub(crate) fn recurse(s: &mut Session, p: &mut ParseState<'_>, expr: Node) -> SqlResult<Node> {
    s.check_stack()?;
    Ok(match expr {
        Node::ColumnRef(column) => return column::transform_column_ref(s, p, *column),
        Node::ParamRef(param) => return transform_param_ref(s, p, &param),
        Node::A_Const(literal) => make_const(s, p, *literal)?.into(),
        Node::A_Indirection(i) => return transform_indirection(s, p, *i),
        Node::A_ArrayExpr(array) => {
            let array = case::transform_array(s, p, *array, None)?;
            array.into()
        }
        Node::TypeCast(cast) => return transform_type_cast(s, p, *cast),
        Node::CollateClause(clause) => return transform_collate(s, p, *clause),
        Node::A_Expr(a) => return operator::transform_operator(s, p, *a),
        Node::BoolExpr(b) => return transform_bool(s, p, *b),
        Node::FuncCall(call) => return transform_call(s, p, *call),
        Node::MultiAssignRef(assign) => return sublink::transform_multi_assign(s, p, *assign),
        Node::GroupingFunc(g) => return transform_grouping_func(s, p, *g),
        Node::MergeSupportFunc(f) => return transform_merge_support(p, *f),
        Node::NamedArgExpr(mut named) => {
            named.arg = Some(part(s, p, named.arg)?);
            Node::NamedArgExpr(named)
        }
        Node::SubLink(link) => return sublink::transform_sub_link(s, p, *link),
        Node::CaseExpr(case) => return case::transform_case(s, p, *case),
        Node::RowExpr(row) => case::transform_row(s, p, *row, false)?.into(),
        Node::CoalesceExpr(c) => return case::transform_coalesce(s, p, *c),
        Node::MinMaxExpr(m) => return case::transform_min_max(s, p, *m),
        Node::SQLValueFunction(f) => values::transform_value_function(s, *f)?.into(),
        Node::XmlExpr(x) => return xml::transform_xml(s, p, *x),
        Node::XmlSerialize(x) => return xml::transform_xml_serialize(s, p, *x),
        Node::NullTest(mut test) => {
            let arg = part(s, p, test.arg.take())?;
            let of = expr_type(s, &arg)?;
            test.argisrow = type_is_rowtype(s, of)?;
            test.arg = Some(arg);
            Node::NullTest(test)
        }
        Node::BooleanTest(test) => return transform_boolean_test(s, p, *test),
        Node::CurrentOfExpr(current) => return transform_current_of(s, p, *current),
        Node::SetToDefault(d) => {
            let message = "DEFAULT is not allowed in this context";
            return Err(p.error(states::SYNTAX_ERROR, message, d.location));
        }
        // The grammar makes the first; the second comes from the clauses that are analysed twice.
        expr @ (Node::CaseTestExpr(_) | Node::Var(_)) => expr,
        other => return super::json::transform_json(s, p, other),
    })
}

/// The error of a conversion there is no way to make.
pub(crate) fn cannot_cast(
    s: &mut Session,
    p: &ParseState<'_>,
    from: Oid,
    to: Oid,
    location: i32,
) -> SqlResult<SqlError> {
    let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
    Ok(p.error(states::CANNOT_COERCE, format!("cannot cast type {from} to {to}"), location))
}

/// The error of a function that gives rows where a value is chosen by a condition.
pub(crate) fn refuse_sets(
    p: &ParseState<'_>,
    before: Option<super::state::RowSource>,
    construct: &str,
) -> SqlResult<()> {
    let Some(last) = p.top.last_set.filter(|last| Some(*last) != before) else { return Ok(()) };
    let message = format!("set-returning functions are not allowed in {construct}");
    let error = p.error(states::FEATURE_NOT_SUPPORTED, message, last.location);
    Err(error
        .hint("You might be able to move the set-returning function into a LATERAL FROM item."))
}

fn transform_indirection(
    s: &mut Session,
    p: &mut ParseState<'_>,
    i: A_Indirection,
) -> SqlResult<Node> {
    let before = p.top.last_set;
    let mut result = part(s, p, i.arg)?;
    let location = expr_location(&result);
    let mut subscripts = Vec::new();
    let subscript = |s: &mut Session,
                     p: &mut ParseState<'_>,
                     result: Node,
                     subscripts: &mut Vec<teseladb_rel_nodes::A_Indices>|
     -> SqlResult<Node> {
        if subscripts.is_empty() {
            return Ok(result);
        }
        let is = describe(s, &result)?;
        let written = std::mem::take(subscripts);
        let of = (is.oid, is.modifier);
        Ok(container_subscripts(s, p, Some(result), of, written, false)?.into())
    };
    for step in i.indirection {
        match step {
            Node::A_Indices(indices) => subscripts.push(*indices),
            Node::A_Star(_) => return Err(wrong_star(p, location)),
            step => {
                result = subscript(s, p, result, &mut subscripts)?;
                let name = step.as_string().unwrap_or_default();
                result = member_of(s, p, result, name, before, location)?;
            }
        }
    }
    subscript(s, p, result, &mut subscripts)
}

fn transform_type_cast(s: &mut Session, p: &mut ParseState<'_>, cast: TypeCast) -> SqlResult<Node> {
    let name = cast.type_name.ok_or_else(|| SqlError::internal("a cast lacks its type"))?;
    let (to, typmod) = typename_type_id_and_mod(s, &name, p.text)?;
    // An array knows the type it is made of, so that one without elements can be.
    let expr = match needed(cast.arg)? {
        Node::A_ArrayExpr(array) => {
            let (base, typmod) = get_base_type_and_typmod(s, to, typmod)?;
            let element = get_element_type(s, base)?;
            let wanted = element.is_valid().then_some((base, element, typmod));
            case::transform_array(s, p, *array, wanted)?.into()
        }
        arg => recurse(s, p, arg)?,
    };
    let from = expr_type(s, &expr)?;
    if !from.is_valid() {
        return Ok(expr);
    }
    let location = if cast.location < 0 { name.location } else { cast.location };
    let context = CoercionContext::CoercionExplicit;
    let how = Coercion { typmod, context, form: CoercionForm::CoerceExplicitCast, location };
    let written = if location < 0 { expr_location(&expr) } else { location };
    match coerce_to_target_type(s, p, expr, from, to, how)? {
        Some(result) => Ok(result),
        None => Err(cannot_cast(s, p, from, to, written)?),
    }
}

fn transform_collate(
    s: &mut Session,
    p: &mut ParseState<'_>,
    clause: CollateClause,
) -> SqlResult<Node> {
    let arg = part(s, p, clause.arg)?;
    let of = expr_type(s, &arg)?;
    if of != t::UNKNOWNOID && !type_is_collatable(s, of)? {
        let message = format!("collations are not supported by type {}", format_type_be(s, of)?);
        return Err(p.error(states::DATATYPE_MISMATCH, message, clause.location));
    }
    let coll_oid = lookup_collation(s, &clause.collname, p.text, clause.location)?;
    Ok(CollateExpr { arg: Some(arg), coll_oid, location: clause.location }.into())
}

fn transform_bool(s: &mut Session, p: &mut ParseState<'_>, b: BoolExpr) -> SqlResult<Node> {
    let name = match b.boolop {
        BoolExprType::AndExpr => "AND",
        BoolExprType::OrExpr => "OR",
        BoolExprType::NotExpr => "NOT",
    };
    let mut args = Vec::with_capacity(b.args.len());
    for arg in b.args {
        let arg = recurse(s, p, arg)?;
        args.push(coerce_to_boolean(s, p, arg, name)?);
    }
    Ok(BoolExpr { args, ..b }.into())
}

fn transform_boolean_test(
    s: &mut Session,
    p: &mut ParseState<'_>,
    test: BooleanTest,
) -> SqlResult<Node> {
    let name = match test.booltesttype {
        BoolTestType::IsTrue => "IS TRUE",
        BoolTestType::IsNotTrue => "IS NOT TRUE",
        BoolTestType::IsFalse => "IS FALSE",
        BoolTestType::IsNotFalse => "IS NOT FALSE",
        BoolTestType::IsUnknown => "IS UNKNOWN",
        BoolTestType::IsNotUnknown => "IS NOT UNKNOWN",
    };
    let arg = part(s, p, test.arg)?;
    let arg = Some(coerce_to_boolean(s, p, arg, name)?);
    Ok(BooleanTest { arg, ..test }.into())
}

fn transform_merge_support(p: &ParseState<'_>, f: MergeSupportFunc) -> SqlResult<Node> {
    let is_merge = |kind: ExprKind| kind == ExprKind::MergeReturning;
    if !is_merge(p.top.expr_kind) && !p.outer.iter().any(|level| is_merge(level.expr_kind)) {
        let message = "MERGE_ACTION() can only be used in the RETURNING list of a MERGE command";
        return Err(p.error(states::SYNTAX_ERROR, message, f.location));
    }
    Ok(f.into())
}

fn transform_current_of(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut current: CurrentOfExpr,
) -> SqlResult<Node> {
    let target = p.top.target_item.as_ref();
    let target = target.ok_or_else(|| SqlError::internal("CURRENT OF is of no table"))?;
    current.cvarno = target.rtindex as u32;
    // The name can be of a variable of the language the statement is in.
    if let (Some(name), Some(hooks)) = (&current.cursor_name, p.hooks.clone()) {
        let column = ColumnRef { fields: vec![Node::string(&**name)], location: -1 };
        let mut found = hooks.pre_column_ref(s, &column)?;
        if found.is_none() {
            found = hooks.post_column_ref(s, &column, None)?;
        }
        if let Some(Node::Param(param)) = found
            && param.paramkind == ParamKind::ParamExtern
            && param.paramtype == t::REFCURSOROID
        {
            current.cursor_name = None;
            current.cursor_param = param.paramid;
        }
    }
    Ok(current.into())
}
