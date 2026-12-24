//! Translated from parser/parse_coerce.c of the reference (see NOTICE). The conversions between types.

mod common;
mod row;
#[cfg(test)]
mod tests;

pub use common::*;
pub use teseladb_rel_catalog::coercion::*;

use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type, get_base_type_and_typmod, get_element_type, get_function,
    get_typcollation, get_type, type_is_collatable,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    ArrayCoerceExpr, CaseTestExpr, CoerceToDomain, CoerceViaIO, CoercionContext, CoercionForm,
    CollateExpr, Const, ConvertRowtypeExpr, Node, Param, ParamKind, expr_location,
};

use super::build::{
    apply_relabel_type, bool_const, func_expr, int4_const, null_const, relabel, returns_set,
};
use super::state::ParseState;
use super::type_name::string_type_datum;

/// How a conversion was asked for.
#[derive(Clone, Copy, Debug)]
pub struct Coercion {
    /// The modifier wanted.
    pub typmod: i32,
    /// What conversions are allowed.
    pub context: CoercionContext,
    /// How the conversion is written back.
    pub form: CoercionForm,
    /// Where it was written, or -1.
    pub location: i32,
}

impl Coercion {
    /// One that is not written, with the conversions of a context.
    pub fn unwritten(context: CoercionContext, typmod: i32) -> Coercion {
        Coercion { typmod, context, form: CoercionForm::CoerceImplicitCast, location: -1 }
    }
}

/// Whether the conversion made a node or gave back the one it got.
type Changed = (Node, bool);

fn need(node: Option<Node>) -> SqlResult<Node> {
    node.ok_or_else(|| SqlError::internal("an expression lacks a part"))
}

/// Converts an expression to a type and a modifier, or gives `None` when there is no way: the caller has its own error.
pub fn coerce_to_target_type(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
    from: Oid,
    to: Oid,
    how: Coercion,
) -> SqlResult<Option<Node>> {
    if !can_coerce_type(s, from, to, how.context)? {
        return Ok(None);
    }
    // The collation goes over the conversion; of several, only the outermost counts.
    let mut collate: Option<(Oid, i32)> = None;
    let mut expr = expr;
    while let Node::CollateExpr(c) = expr {
        collate.get_or_insert((c.coll_oid, c.location));
        expr = need(c.arg)?;
    }
    let (result, changed) = convert(s, p, expr, from, to, how)?;
    let hide = changed && !matches!(result, Node::Const(_));
    let result = coerce_type_typmod(s, result, to, how, hide)?;
    collated(s, result, collate, to).map(Some)
}

fn collated(s: &mut Session, arg: Node, collate: Option<(Oid, i32)>, to: Oid) -> SqlResult<Node> {
    match collate {
        Some((coll_oid, location)) if type_is_collatable(s, to)? => {
            Ok(CollateExpr { arg: Some(arg), coll_oid, location }.into())
        }
        _ => Ok(arg),
    }
}

/// Converts an expression to another type, which `can_coerce_type` said is possible. The modifier is not applied, except
/// that of a domain and by the functions that do both at once.
pub fn coerce_type(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    from: Oid,
    to: Oid,
    how: Coercion,
) -> SqlResult<Node> {
    convert(s, p, node, from, to, how).map(|(node, _)| node)
}

fn convert(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    from: Oid,
    to: Oid,
    how: Coercion,
) -> SqlResult<Changed> {
    let Coercion { form, location, .. } = how;
    if from == to {
        return Ok((node, false));
    }
    match to {
        t::ANYOID
        | t::ANYELEMENTOID
        | t::ANYNONARRAYOID
        | t::ANYCOMPATIBLEOID
        | t::ANYCOMPATIBLENONARRAYOID => return Ok((node, false)),
        // The type has to be an array, an enum, a range or a multirange and not a domain over one. A constant without a
        // type goes on to the input function of the pseudotype, which refuses it.
        _ if is_polymorphic(to) && from != t::UNKNOWNOID => {
            let base = get_base_type(s, from)?;
            if base == from {
                return Ok((node, false));
            }
            return Ok((relabel(node, base, form, location).into(), true));
        }
        _ => {}
    }
    let node = match node {
        Node::Const(c) if from == t::UNKNOWNOID => {
            return coerce_unknown(s, p, &c, to, how).map(|n| (n, true));
        }
        Node::Param(param) => match resolve_param(s, p, *param, to, location)? {
            Ok(param) => return Ok((param.into(), false)),
            Err(param) => Node::from(param),
        },
        Node::CollateExpr(c) => {
            let collate = (c.coll_oid, c.location);
            let (arg, _) = convert(s, p, need(c.arg)?, from, to, how)?;
            return collated(s, arg, Some(collate), to).map(|n| (n, true));
        }
        node => node,
    };
    if let Some(path) = find_coercion_pathway(s, to, from, how.context)? {
        return along(s, node, path, to, how).map(|n| (n, true));
    }
    if from == t::RECORDOID && is_complex(s, to)? {
        return row::coerce_record_to_complex(s, p, node, to, how).map(|n| (n, true));
    }
    if (to == t::RECORDOID && is_complex(s, from)?)
        || (to == t::RECORDARRAYOID && is_complex_array(s, from)?)
    {
        return Ok((node, false));
    }
    if type_inherits_from(s, from, to)? || type_is_of_typed_table(s, from, to)? {
        let base = get_base_type(s, from)?;
        let implicit = CoercionForm::CoerceImplicitCast;
        let arg = if base == from { node } else { relabel(node, base, implicit, location).into() };
        let row =
            ConvertRowtypeExpr { arg: Some(arg), resulttype: to, convertformat: form, location };
        return Ok((row.into(), true));
    }
    let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
    let message = format!("failed to find conversion function from {from} to {to}");
    Err(SqlError::internal(message))
}

/// Reads a constant without a type as one of a type. That of a domain is read as its base type, so that its modifier is
/// applied as the conversion asks.
fn coerce_unknown(
    s: &mut Session,
    p: &ParseState<'_>,
    constant: &Const,
    to: Oid,
    how: Coercion,
) -> SqlResult<Node> {
    let (base, typmod) = get_base_type_and_typmod(s, to, how.typmod)?;
    // Only the intervals read their text by their modifier.
    let input = if base == t::INTERVALOID { typmod } else { -1 };
    let form = get_type(s, base)?;
    let text = constant.constvalue.as_ref().map(|v| v.as_str()).transpose()?;
    let value =
        string_type_datum(s, &form, text, input).map_err(|e| p.called_at(e, constant.location))?;
    let read = Const {
        consttype: base,
        consttypmod: input,
        constcollid: form.typcollation,
        constlen: i32::from(form.typlen),
        constvalue: value,
        constbyval: form.typbyval,
        location: constant.location,
    };
    if base == to {
        return Ok(read.into());
    }
    coerce_to_domain(s, read.into(), (base, typmod), to, how, false)
}

/// Gives a parameter whose type was not known the one that is wanted; `Err` gives back any other.
fn resolve_param(
    s: &mut Session,
    p: &mut ParseState<'_>,
    param: Param,
    to: Oid,
    location: i32,
) -> SqlResult<Result<Param, Param>> {
    let at = param.location;
    let text = p.text;
    let refused = |error: SqlError| match text {
        Some(text) => error.at(text, at),
        None => error,
    };
    let Some(params) = p.params.as_mut().filter(|params| !params.fixed) else {
        return Ok(Err(param));
    };
    if param.paramkind != ParamKind::ParamExtern || param.paramtype != t::UNKNOWNOID {
        return Ok(Err(param));
    }
    let slot = usize::try_from(param.paramid - 1).ok().and_then(|n| params.types.get_mut(n));
    let Some(slot) = slot else {
        let message = format!("there is no parameter ${}", param.paramid);
        return Err(refused(SqlError::new(states::UNDEFINED_PARAMETER, message)));
    };
    if *slot == t::UNKNOWNOID {
        *slot = to;
    } else if *slot != to {
        let detail = format!("{} versus {}", format_type_be(s, *slot)?, format_type_be(s, to)?);
        let message = format!("inconsistent types deduced for parameter ${}", param.paramid);
        let error = SqlError::new(states::AMBIGUOUS_PARAMETER, message).detail(detail);
        return Err(refused(error));
    }
    let leftmost = if location >= 0 && (at < 0 || location < at) { location } else { at };
    Ok(Ok(Param {
        paramtype: to,
        paramtypmod: -1,
        paramcollid: get_typcollation(s, to)?,
        location: leftmost,
        ..param
    }))
}

/// Converts by a path that was found.
fn along(
    s: &mut Session,
    node: Node,
    path: CoercionPath,
    to: Oid,
    how: Coercion,
) -> SqlResult<Node> {
    let (base, typmod) = get_base_type_and_typmod(s, to, how.typmod)?;
    if path != CoercionPath::Relabel {
        let result = build_coercion(s, node, path, base, Coercion { typmod, ..how })?;
        if base == to {
            return Ok(result);
        }
        return coerce_to_domain(s, result, (base, typmod), to, how, true);
    }
    if base == to {
        return Ok(relabel(node, to, how.form, how.location).into());
    }
    coerce_to_domain(s, node, (base, typmod), to, how, false)
}

/// Makes a value of the base type of a domain one of the domain, which checks its constraints. A type that is not a domain
/// leaves it as it is.
pub fn coerce_to_domain(
    s: &mut Session,
    mut arg: Node,
    (base, typmod): (Oid, i32),
    to: Oid,
    how: Coercion,
    hide: bool,
) -> SqlResult<Node> {
    if base == to {
        return Ok(arg);
    }
    if hide {
        hide_coercion(&mut arg)?;
    }
    // The modifier of the domain is applied apart, and is not written back.
    let inner = Coercion { typmod, form: CoercionForm::CoerceImplicitCast, ..how };
    let arg = coerce_type_typmod(s, arg, base, inner, false)?;
    let domain = CoerceToDomain {
        arg: Some(arg),
        resulttype: to,
        resulttypmod: -1,
        resultcollid: Oid::INVALID,
        coercionformat: how.form,
        location: how.location,
    };
    Ok(domain.into())
}

/// Applies a modifier to a value that is of the type already.
fn coerce_type_typmod(
    s: &mut Session,
    mut node: Node,
    to: Oid,
    how: Coercion,
    hide: bool,
) -> SqlResult<Node> {
    let own = describe(s, &node)?;
    if own.modifier == how.typmod {
        return Ok(node);
    }
    if hide {
        hide_coercion(&mut node)?;
    }
    let path = if how.typmod < 0 { None } else { find_typmod_coercion_function(s, to)? };
    match path {
        Some(path) => build_coercion(s, node, path, to, how),
        None => {
            let label = (to, how.typmod, own.collation);
            apply_relabel_type(s, node, label, how.form, how.location)
        }
    }
}

/// Marks a conversion as one that is not written back.
fn hide_coercion(node: &mut Node) -> SqlResult<()> {
    let form = match node {
        Node::FuncExpr(n) => &mut n.funcformat,
        Node::RelabelType(n) => &mut n.relabelformat,
        Node::CoerceViaIO(n) => &mut n.coerceformat,
        Node::ArrayCoerceExpr(n) => &mut n.coerceformat,
        Node::ConvertRowtypeExpr(n) => &mut n.convertformat,
        Node::RowExpr(n) => &mut n.row_format,
        Node::CoerceToDomain(n) => &mut n.coercionformat,
        other => return Err(SqlError::internal(format!("unsupported node type: {}", other.tag()))),
    };
    *form = CoercionForm::CoerceImplicitCast;
    Ok(())
}

fn build_coercion(
    s: &mut Session,
    node: Node,
    path: CoercionPath,
    to: Oid,
    how: Coercion,
) -> SqlResult<Node> {
    let Coercion { form, location, .. } = how;
    match path {
        CoercionPath::Function(function) => {
            let arguments = get_function(s, function)?.pronargs;
            let mut args = vec![node];
            if arguments >= 2 {
                args.push(int4_const(how.typmod).into());
            }
            if arguments == 3 {
                let explicit = how.context == CoercionContext::CoercionExplicit;
                args.push(bool_const(explicit).into());
            }
            let mut call = func_expr(function, to, args, form);
            call.location = location;
            Ok(call.into())
        }
        CoercionPath::Array => build_array_coercion(s, node, to, how),
        CoercionPath::ViaIo => Ok(CoerceViaIO {
            arg: Some(node),
            resulttype: to,
            resultcollid: Oid::INVALID,
            coerceformat: form,
            location,
        }
        .into()),
        CoercionPath::Relabel => {
            Err(SqlError::internal("unsupported pathtype in build_coercion_expression"))
        }
    }
}

/// Converts each element of an array: the expression of one has a `CaseTestExpr` in its place.
fn build_array_coercion(s: &mut Session, node: Node, to: Oid, how: Coercion) -> SqlResult<Node> {
    let own = describe(s, &node)?;
    let (source, type_mod) = get_base_type_and_typmod(s, own.oid, own.modifier)?;
    let from = get_element_type(s, source)?;
    let element = CaseTestExpr { type_id: from, type_mod, collation: Oid::INVALID };
    let element_type = get_element_type(s, to)?;
    let mut apart = ParseState::default();
    let converted = coerce_to_target_type(s, &mut apart, element.into(), from, element_type, how)?;
    let Some(elemexpr) = converted else {
        return Err(SqlError::internal("failed to coerce array element type as expected"));
    };
    let resulttypmod = describe(s, &elemexpr)?.modifier;
    Ok(ArrayCoerceExpr {
        arg: Some(node),
        elemexpr: Some(elemexpr),
        resulttype: to,
        resulttypmod,
        resultcollid: Oid::INVALID,
        coerceformat: how.form,
        location: how.location,
    }
    .into())
}

fn checked_argument(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    (to, typmod): (Oid, i32),
    construct: &str,
) -> SqlResult<Node> {
    let from = describe(s, &node)?.oid;
    let mut location = expr_location(&node);
    let mut node = node;
    if from != to {
        let how = Coercion::unwritten(CoercionContext::CoercionAssignment, typmod);
        let Some(converted) = coerce_to_target_type(s, p, node, from, to, how)? else {
            let (to, from) = (format_type_be(s, to)?, format_type_be(s, from)?);
            let message = format!("argument of {construct} must be type {to}, not type {from}");
            return Err(p.at(SqlError::new(states::DATATYPE_MISMATCH, message), location));
        };
        location = expr_location(&converted);
        node = converted;
    }
    if returns_set(&node) {
        let message = format!("argument of {construct} must not return a set");
        return Err(p.at(SqlError::new(states::DATATYPE_MISMATCH, message), location));
    }
    Ok(node)
}

/// Makes the argument of a construct, such as `WHERE`, a boolean.
pub fn coerce_to_boolean(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    construct: &str,
) -> SqlResult<Node> {
    checked_argument(s, p, node, (t::BOOLOID, -1), construct)
}

/// Makes the argument of a construct, such as `LIMIT`, of a type with a modifier.
pub fn coerce_to_specific_type_typmod(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    to: (Oid, i32),
    construct: &str,
) -> SqlResult<Node> {
    checked_argument(s, p, node, to, construct)
}

/// The same without a modifier.
pub fn coerce_to_specific_type(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    to: Oid,
    construct: &str,
) -> SqlResult<Node> {
    checked_argument(s, p, node, (to, -1), construct)
}

/// The null of a type that can be a domain, whose constraints it has to meet.
pub fn coerce_null_to_domain(
    s: &mut Session,
    oid: Oid,
    typmod: i32,
    collation: Oid,
) -> SqlResult<Node> {
    let (base, base_typmod) = get_base_type_and_typmod(s, oid, typmod)?;
    let null = null_const(s, base, base_typmod, collation)?;
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    coerce_to_domain(s, null.into(), (base, base_typmod), oid, how, false)
}

/// The conversions for the slot [`teseladb_rel_nodes::hooks::Coercer`] of the session.
pub fn coercer(
    s: &mut Session,
    node: Node,
    from: Oid,
    (to, typmod): (Oid, i32),
    context: CoercionContext,
) -> SqlResult<Option<Node>> {
    let mut apart = ParseState::default();
    coerce_to_target_type(s, &mut apart, node, from, to, Coercion::unwritten(context, typmod))
}
