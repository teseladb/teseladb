//! The type, the modifier and the collation of an expression. Translated from nodes/nodeFuncs.c of the reference (see
//! NOTICE).

pub use teseladb_rel_core::result_type::type_name;

use crate::{CoercionForm, FuncExpr, Node, SubLink, SubLinkType, TargetEntry, XmlExprOp};
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{
    Attribute, Oid, Session, SqlError, SqlResult, TupleDesc, functions, states,
};

/// What a value is: its type, its modifier and its collation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Typed {
    /// The type.
    pub oid: Oid,
    /// Its modifier, -1 without one.
    pub modifier: i32,
    /// Its collation, 0 when the type has none.
    pub collation: Oid,
}

fn typed(oid: Oid, modifier: i32, collation: Oid) -> Typed {
    Typed { oid, modifier, collation }
}

fn plain(oid: Oid) -> Typed {
    typed(oid, -1, Oid::INVALID)
}

/// The expression a node has to have.
pub fn need(node: Option<&Node>) -> SqlResult<&Node> {
    node.ok_or_else(|| SqlError::internal("an expression lacks a part"))
}

/// The type of an expression.
pub fn expr_type(s: &mut Session, node: &Node) -> SqlResult<Oid> {
    Ok(describe(s, node)?.oid)
}

/// The array type of a type, or the type when it is an array already; 0 when there is none.
pub fn promoted_array_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let Some(info) = s.catalog().type_info(s, type_oid)? else {
        return Ok(Oid::INVALID);
    };
    if info.array.is_valid() {
        return Ok(info.array);
    }
    let handler = info.row.oid(t::TYPSUBSCRIPT)?;
    let is_array = handler == functions::F_ARRAY_SUBSCRIPT_HANDLER && info.element.is_valid();
    Ok(if is_array { type_oid } else { Oid::INVALID })
}

/// The array type of the column of an `ARRAY(...)`.
fn array_of(s: &mut Session, column: Oid) -> SqlResult<Oid> {
    let array = promoted_array_type(s, column)?;
    if array.is_valid() {
        return Ok(array);
    }
    let name = type_name(s, column);
    Err(SqlError::new(
        states::UNDEFINED_OBJECT,
        format!("could not find array type for data type {name}"),
    ))
}

/// The type, the modifier and the collation of an expression.
pub fn describe(s: &mut Session, node: &Node) -> SqlResult<Typed> {
    Ok(match node {
        Node::Var(n) => typed(n.vartype, n.vartypmod, n.varcollid),
        Node::Const(n) => typed(n.consttype, n.consttypmod, n.constcollid),
        Node::Param(n) => typed(n.paramtype, n.paramtypmod, n.paramcollid),
        Node::Aggref(n) => typed(n.aggtype, -1, n.aggcollid),
        Node::GroupingFunc(_) => plain(t::INT4OID),
        Node::WindowFunc(n) => typed(n.wintype, -1, n.wincollid),
        Node::MergeSupportFunc(n) => typed(n.msftype, -1, n.msfcollid),
        Node::SubscriptingRef(n) => typed(n.refrestype, n.reftypmod, n.refcollid),
        Node::FuncExpr(n) => typed(n.funcresulttype, length_of(n), n.funccollid),
        Node::NamedArgExpr(n) => describe(s, need(n.arg.as_ref())?)?,
        Node::OpExpr(n) => typed(n.opresulttype, -1, n.opcollid),
        Node::DistinctExpr(n) => typed(n.opresulttype, -1, n.opcollid),
        Node::NullIfExpr(n) => {
            // The result is the first argument or null.
            let modifier = describe(s, need(n.args.first())?)?.modifier;
            typed(n.opresulttype, modifier, n.opcollid)
        }
        Node::ScalarArrayOpExpr(_)
        | Node::BoolExpr(_)
        | Node::RowCompareExpr(_)
        | Node::NullTest(_)
        | Node::BooleanTest(_)
        | Node::JsonIsPredicate(_)
        | Node::CurrentOfExpr(_) => plain(t::BOOLOID),
        Node::SubLink(n) => sub_link(s, n)?,
        Node::SubPlan(n) => match n.sub_link_type {
            SubLinkType::ExprSublink => {
                typed(n.first_col_type, n.first_col_typmod, n.first_col_collation)
            }
            SubLinkType::ArraySublink => {
                let array = array_of(s, n.first_col_type)?;
                typed(array, n.first_col_typmod, n.first_col_collation)
            }
            SubLinkType::MultiexprSublink => plain(t::RECORDOID),
            _ => plain(t::BOOLOID),
        },
        Node::AlternativeSubPlan(n) => describe(s, need(n.subplans.first())?)?,
        Node::FieldSelect(n) => typed(n.resulttype, n.resulttypmod, n.resultcollid),
        Node::FieldStore(n) => plain(n.resulttype),
        Node::RelabelType(n) => typed(n.resulttype, n.resulttypmod, n.resultcollid),
        Node::CoerceViaIO(n) => typed(n.resulttype, -1, n.resultcollid),
        Node::ArrayCoerceExpr(n) => typed(n.resulttype, n.resulttypmod, n.resultcollid),
        Node::ConvertRowtypeExpr(n) => plain(n.resulttype),
        Node::CollateExpr(n) => {
            Typed { collation: n.coll_oid, ..describe(s, need(n.arg.as_ref())?)? }
        }
        Node::CaseExpr(n) => {
            let mut results = vec![n.defresult.as_ref()];
            for arm in &n.args {
                let Node::CaseWhen(arm) = arm else {
                    let message = format!("a CASE holds a {}", arm.tag());
                    return Err(SqlError::internal(message));
                };
                results.push(arm.result.as_ref());
            }
            typed(n.casetype, shared_modifier(s, n.casetype, &results)?, n.casecollid)
        }
        Node::CaseTestExpr(n) => typed(n.type_id, n.type_mod, n.collation),
        Node::ArrayExpr(n) => {
            let of = if n.multidims { n.array_typeid } else { n.element_typeid };
            let elements: Vec<_> = n.elements.iter().map(Some).collect();
            typed(n.array_typeid, shared_modifier(s, of, &elements)?, n.array_collid)
        }
        Node::RowExpr(n) => plain(n.row_typeid),
        Node::CoalesceExpr(n) => {
            let args: Vec<_> = n.args.iter().map(Some).collect();
            typed(n.coalescetype, shared_modifier(s, n.coalescetype, &args)?, n.coalescecollid)
        }
        Node::MinMaxExpr(n) => {
            let args: Vec<_> = n.args.iter().map(Some).collect();
            typed(n.minmaxtype, shared_modifier(s, n.minmaxtype, &args)?, n.minmaxcollid)
        }
        Node::SQLValueFunction(n) => {
            let collation = if n.type_ == t::NAMEOID { Oid(950) } else { Oid::INVALID };
            typed(n.type_, n.typmod, collation)
        }
        Node::XmlExpr(n) => match n.op {
            XmlExprOp::IsDocument => plain(t::BOOLOID),
            // Its text is of parts without a collation, so it has the default one.
            XmlExprOp::IsXmlserialize => typed(t::TEXTOID, -1, DEFAULT_COLLATION_OID),
            _ => plain(t::XMLOID),
        },
        Node::JsonValueExpr(n) => describe(s, need(n.formatted_expr.as_ref())?)?,
        Node::JsonConstructorExpr(n) => {
            let made_by = n.coercion.as_ref().or(n.func.as_ref());
            let collation = made_by.map_or(Ok(Oid::INVALID), |m| Ok(describe(s, m)?.collation))?;
            n.returning.as_ref().map_or(plain(t::JSONOID), |r| typed(r.typid, r.typmod, collation))
        }
        Node::JsonExpr(n) => n
            .returning
            .as_ref()
            .map_or(plain(t::BOOLOID), |r| typed(r.typid, r.typmod, n.collation)),
        Node::JsonBehavior(n) => describe(s, need(n.expr.as_ref())?)?,
        Node::CoerceToDomain(n) => typed(n.resulttype, n.resulttypmod, n.resultcollid),
        Node::CoerceToDomainValue(n) => typed(n.type_id, n.type_mod, n.collation),
        Node::SetToDefault(n) => typed(n.type_id, n.type_mod, n.collation),
        Node::NextValueExpr(n) => plain(n.type_id),
        Node::InferenceElem(n) => typed(expr_type(s, need(n.expr.as_ref())?)?, -1, n.infercollid),
        Node::ReturningExpr(n) => describe(s, need(n.retexpr.as_ref())?)?,
        Node::PlaceHolderVar(n) => describe(s, need(n.phexpr.as_ref())?)?,
        Node::TargetEntry(n) => describe(s, need(n.expr.as_ref())?)?,
        Node::List(items) => describe(s, need(items.first())?)?,
        other => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    })
}

/// The modifier a conversion applies: the second argument of its function.
fn length_of(call: &FuncExpr) -> i32 {
    let cast = matches!(
        call.funcformat,
        CoercionForm::CoerceExplicitCast | CoercionForm::CoerceImplicitCast
    );
    match &call.args[..] {
        [_, Node::Const(c)] | [_, Node::Const(c), _] if cast && c.consttype == t::INT4OID => {
            c.constvalue.as_ref().and_then(|v| v.as_i32().ok()).unwrap_or(-1)
        }
        _ => -1,
    }
}

/// The modifier of some alternatives when all are of the type and have the same one, or -1.
fn shared_modifier(s: &mut Session, of: Oid, all: &[Option<&Node>]) -> SqlResult<i32> {
    let mut shared = None;
    for one in all {
        let Some(one) = one else { return Ok(-1) };
        let one = describe(s, one)?;
        if one.modifier < 0 || one.oid != of || shared.is_some_and(|m| m != one.modifier) {
            return Ok(-1);
        }
        shared = Some(one.modifier);
    }
    Ok(shared.unwrap_or(-1))
}

/// What a query inside an expression gives: its first column, or whether there are rows.
fn sub_link(s: &mut Session, link: &SubLink) -> SqlResult<Typed> {
    match link.sub_link_type {
        SubLinkType::ExprSublink | SubLinkType::ArraySublink => {}
        SubLinkType::MultiexprSublink => return Ok(plain(t::RECORDOID)),
        _ => return Ok(plain(t::BOOLOID)),
    }
    let Some(Node::Query(query)) = &link.subselect else {
        return Err(SqlError::internal("cannot get type for untransformed sublink"));
    };
    let column = describe(s, need(query.target_list.first())?)?;
    if link.sub_link_type == SubLinkType::ExprSublink {
        return Ok(column);
    }
    Ok(Typed { oid: array_of(s, column.oid)?, ..column })
}

/// The entry of a target list.
pub fn target(node: &Node) -> SqlResult<&TargetEntry> {
    match node {
        Node::TargetEntry(entry) => Ok(entry),
        other => Err(SqlError::internal(format!("a target list holds a {}", other.tag()))),
    }
}

/// The columns a target list gives; the ones for the executor alone too, unless `clean`.
pub fn target_desc(s: &mut Session, list: &[Node], clean: bool) -> SqlResult<TupleDesc> {
    let mut attributes = Vec::with_capacity(list.len());
    for entry in list {
        let entry = target(entry)?;
        if clean && entry.resjunk {
            continue;
        }
        let t = describe(s, need(entry.expr.as_ref())?)?;
        let name = entry.resname.as_deref().unwrap_or("");
        attributes.push(Attribute::new(name, t.oid, t.modifier, t.collation));
    }
    Ok(TupleDesc::new(attributes))
}
