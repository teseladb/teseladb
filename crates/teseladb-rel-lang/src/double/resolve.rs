//! The names of an expression of a definition, resolved with the pieces of the analysis there are: what fills the slot
//! `Definitions` in the tests.

use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::system_attributes;
use teseladb_rel_catalog::lsyscache::{get_attname, get_opname};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{Definition, DefinitionScope};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::*;
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_to_boolean, coerce_to_target_type};
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::func::{CallShape, FuncDetail, function_detail, make_arguments};
use teseladb_rel_parse::analyze::oper::make_operator;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::type_name::{lookup_collation, typename_type_id_and_mod};
use teseladb_rel_plan::util::make::constant;

use crate::cast::text_of;

/// A relation whose columns can be used, with its alias.
type Known = (Rc<Relation>, Option<String>);

/// `Definitions`
pub fn define(s: &mut Session, node: &Node, scope: &DefinitionScope<'_>) -> SqlResult<Definition> {
    let mut known = Vec::new();
    let mut rtable = Vec::new();
    for (oid, alias) in scope.relations {
        let relation = s.relation(*oid)?;
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteRelation,
            relid: *oid,
            relkind: relation.kind,
            ..RangeTblEntry::default()
        };
        rtable.push(entry.into());
        known.push((relation, alias.map(str::to_owned)));
    }
    let mut p = ParseState { text: scope.text, ..ParseState::default() };
    let mut expr = expression(s, &mut p, node, &known)?;
    if let Some(clause) = scope.condition {
        expr = coerce_to_boolean(s, &mut p, expr, clause)?;
    }
    assign_expr_collations(s, &p, &mut expr)?;
    Ok(Definition { expr, rtable })
}

/// A constant as it is written.
fn literal(s: &mut Session, c: &A_Const) -> SqlResult<Node> {
    let (of, value): (Oid, Option<Datum>) = match &c.val {
        _ if c.isnull => (pg_type::UNKNOWNOID, None),
        Node::Integer(n) => (pg_type::INT4OID, Some((*n).into())),
        Node::Boolean(b) => (pg_type::BOOLOID, Some((*b).into())),
        Node::String(text) => (pg_type::UNKNOWNOID, Some(Datum::text(text))),
        Node::Float(text) => {
            let info = s.type_info(pg_type::NUMERICOID)?;
            let args = [Some(Datum::text(text)), Some(Oid::INVALID.into()), Some((-1i32).into())];
            (pg_type::NUMERICOID, s.call(info.io[0], Oid::INVALID, &args)?)
        }
        other => panic!("{other:?}"),
    };
    let made = constant(s, of, -1, Oid::INVALID, value)?;
    Ok(Const { location: c.location, ..made }.into())
}

fn column(known: &[Known], c: &ColumnRef, text: Option<&str>) -> SqlResult<Node> {
    let names: Vec<&str> = c.fields.iter().filter_map(Node::as_string).collect();
    let (table, name) = match names[..] {
        [name] => (None, name),
        [table, name] => (Some(table), name),
        _ => panic!("{names:?}"),
    };
    let at = |e: SqlError| match text {
        Some(text) => e.at(text, c.location),
        None => e,
    };
    let of = |k: &Known| k.1.clone().unwrap_or_else(|| k.0.name.to_string());
    if let Some(table) = table
        && !known.iter().any(|k| of(k) == table)
    {
        let message = format!("missing FROM-clause entry for table \"{table}\"");
        return Err(at(SqlError::new(states::UNDEFINED_TABLE, message)));
    }
    for (i, one) in known.iter().enumerate() {
        if table.is_some_and(|t| of(one) != t) {
            continue;
        }
        let varno = i as i32 + 1;
        let var = Var { varno, varnosyn: varno as u32, location: c.location, ..Var::default() };
        let found = one.0.desc.attributes.iter().position(|a| *a.name == *name && !a.dropped);
        let is_row = table.is_none() && found.is_none() && of(one) == name;
        if c.fields.len() > names.len() || is_row {
            let vartype = one.0.row.oid(teseladb_rel_core::ids::pg_class::RELTYPE)?;
            return Ok(Var { vartype, vartypmod: -1, ..var }.into());
        }
        if let Some(found) = found {
            let a = &one.0.desc.attributes[found];
            return Ok(Var {
                varattno: found as i16 + 1,
                varattnosyn: found as i16 + 1,
                vartype: a.type_oid,
                vartypmod: a.type_mod,
                varcollid: a.collation,
                ..var
            }
            .into());
        }
        if let Some(system) = system_attributes(one.0.oid).find(|a| a.attname == name) {
            return Ok(Var {
                varattno: system.attnum,
                varattnosyn: system.attnum,
                vartype: system.atttypid,
                vartypmod: -1,
                ..var
            }
            .into());
        }
    }
    let message = match table {
        Some(table) => format!("column {table}.{name} does not exist"),
        None => format!("column \"{name}\" does not exist"),
    };
    Err(at(SqlError::new(states::UNDEFINED_COLUMN, message)))
}

fn is_regclass(c: &TypeCast) -> bool {
    let name = c.type_name.as_ref().and_then(|n| n.names.last());
    name.and_then(Node::as_string) == Some("regclass")
}

/// An expression over the columns of some relations.
pub fn expression(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: &Node,
    known: &[Known],
) -> SqlResult<Node> {
    let one = |arg: &Option<Node>| arg.clone().expect("an argument");
    match node {
        Node::A_Const(c) => literal(s, c),
        Node::ColumnRef(c) => column(known, c, p.text),
        Node::ParamRef(r) => {
            let types = &p.params.as_ref().expect("the parameters").types;
            let (paramid, paramtype) = (r.number, types[r.number as usize - 1]);
            let location = r.location;
            Ok(Param { paramid, paramtype, paramtypmod: -1, location, ..Param::default() }.into())
        }
        Node::TypeCast(c) if is_regclass(c) => {
            let Some(Node::A_Const(name)) = &c.arg else { panic!("{c:?}") };
            let name = name.val.as_string().expect("a name");
            let var = RangeVar { relname: Some(name.to_owned()), ..RangeVar::default() };
            let oid = range_var_relid(s, &var, Lookup::default(), None)?;
            constant(s, pg_type::REGCLASSOID, -1, Oid::INVALID, Some(oid.into())).map(Node::from)
        }
        Node::TypeCast(c) => {
            let arg = expression(s, p, &one(&c.arg), known)?;
            let name = c.type_name.as_ref().expect("a type");
            let (to, typmod) = typename_type_id_and_mod(s, name, p.text)?;
            let from = describe(s, &arg)?.oid;
            let how = Coercion {
                typmod,
                context: CoercionContext::CoercionExplicit,
                form: CoercionForm::CoerceExplicitCast,
                location: c.location,
            };
            Ok(coerce_to_target_type(s, p, arg, from, to, how)?.expect("a conversion"))
        }
        Node::CollateClause(c) => {
            let arg = expression(s, p, &one(&c.arg), known)?;
            let coll_oid = lookup_collation(s, &c.collname, p.text, c.location)?;
            Ok(CollateExpr { arg: Some(arg), coll_oid, location: c.location }.into())
        }
        Node::NullTest(t) => {
            let arg = expression(s, p, &one(&t.arg), known)?;
            Ok(NullTest { arg: Some(arg), ..(**t).clone() }.into())
        }
        Node::BoolExpr(b) => {
            let mut args = Vec::new();
            for arg in &b.args {
                let arg = expression(s, p, arg, known)?;
                args.push(coerce_to_boolean(s, p, arg, "AND")?);
            }
            Ok(BoolExpr { args, ..(**b).clone() }.into())
        }
        Node::A_Expr(e) if matches!(e.kind, A_Expr_Kind::AexprOp) => {
            let mut side = |s: &mut Session, node: &Option<Node>| {
                node.as_ref().map(|n| expression(s, p, n, known)).transpose()
            };
            let (left, right) = (side(s, &e.lexpr)?, side(s, &e.rexpr)?);
            make_operator(s, p, &e.name, left, right, None, e.location)
        }
        Node::FuncCall(f) => {
            let mut args = Vec::new();
            let mut types = Vec::new();
            for arg in &f.args {
                let arg = expression(s, p, arg, known)?;
                types.push(describe(s, &arg)?.oid);
                args.push(arg);
            }
            let shape =
                CallShape { expand_variadic: true, expand_defaults: true, ..CallShape::default() };
            let found = match function_detail(s, &f.funcname, &mut args, &types, shape)? {
                FuncDetail::Found(found) => found,
                other => panic!("{:?}: {other:?}", f.funcname),
            };
            Ok(FuncExpr {
                funcid: found.oid,
                funcresulttype: found.result,
                funcretset: found.returns_set,
                args: make_arguments(s, p, args, &types, &found.declared)?,
                location: f.location,
                ..FuncExpr::default()
            }
            .into())
        }
        other => panic!("the double does not resolve {other:?}"),
    }
}

/// `Pipeline::deparse` for what is compared as text: the operators and the columns of a table.
pub fn written(s: &mut Session, node: &Node, table: Oid) -> SqlResult<String> {
    match node {
        Node::Var(v) => Ok(get_attname(s, table, v.varattno, false)?.unwrap_or_default()),
        Node::Const(c) => match &c.constvalue {
            Some(value) => text_of(s, value, c.consttype),
            None => Ok("NULL".to_owned()),
        },
        Node::OpExpr(e) => {
            let args =
                e.args.iter().map(|a| written(s, a, table)).collect::<SqlResult<Vec<_>>>()?;
            let name = get_opname(s, e.opno)?.unwrap_or_default();
            Ok(format!("({})", args.join(&format!(" {name} "))))
        }
        other => Ok(to_text(other)),
    }
}
