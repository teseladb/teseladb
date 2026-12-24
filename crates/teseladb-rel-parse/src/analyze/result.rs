//! Translated from get_expr_result_type and get_expr_result_tupdesc of utils/fmgr/funcapi.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{format_type_be, get_operator};
use teseladb_rel_catalog::typcache::rowtype_desc;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::{Record, bless};
use teseladb_rel_core::result_type::{CallTypes, ResultClass, ResultType, result_type, type_class};
use teseladb_rel_core::{Attribute, Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::typing::{describe, expr_type};

/// What an expression gives and the columns of its rows, also of a function that gives a `record`.
pub fn expr_result_type(s: &mut Session, expr: &Node) -> SqlResult<ResultType> {
    match expr {
        Node::FuncExpr(f) => call_result(s, f.funcid, &f.args, f.funcresulttype, f.inputcollid),
        Node::OpExpr(o) => {
            let function = get_operator(s, o.opno)?.map_or(Oid::INVALID, |form| form.oprcode);
            call_result(s, function, &o.args, o.opresulttype, o.inputcollid)
        }
        Node::RowExpr(r) if r.row_typeid == t::RECORDOID => {
            let mut columns = Vec::with_capacity(r.args.len());
            for (arg, name) in r.args.iter().zip(&r.colnames) {
                let is = describe(s, arg)?;
                let name = name.as_string().unwrap_or_default();
                columns.push(Attribute::new(name, is.oid, is.modifier, is.collation));
            }
            let desc = bless(s, &TupleDesc::new(columns));
            Ok(ResultType { class: ResultClass::Composite, oid: t::RECORDOID, desc: Some(desc) })
        }
        Node::Const(c) if c.consttype == t::RECORDOID && c.constvalue.is_some() => {
            let (_, oid, typmod) = match &c.constvalue {
                Some(value) => Record::header(value)?,
                None => (0, t::RECORDOID, -1),
            };
            if oid == t::RECORDOID && typmod < 0 {
                return Ok(ResultType { class: ResultClass::Record, oid, desc: None });
            }
            let desc = Some(rowtype_desc(s, oid, typmod)?);
            Ok(ResultType { class: ResultClass::Composite, oid, desc })
        }
        _ => {
            let oid = expr_type(s, expr)?;
            let (class, base) = type_class(s, oid)?;
            let desc = match class {
                ResultClass::Composite | ResultClass::CompositeDomain => {
                    Some(rowtype_desc(s, base, -1)?)
                }
                _ => None,
            };
            Ok(ResultType { class, oid, desc })
        }
    }
}

fn call_result(
    s: &mut Session,
    function: Oid,
    args: &[Node],
    result: Oid,
    collation: Oid,
) -> SqlResult<ResultType> {
    let types = args.iter().map(|a| expr_type(s, a)).collect::<SqlResult<Vec<_>>>()?;
    result_type(s, function, Some(CallTypes { args: &types, result, collation }), None)
}

/// The columns of the rows an expression gives; an error when they are not known or it does not give rows.
pub fn expr_result_desc(s: &mut Session, expr: &Node) -> SqlResult<Rc<TupleDesc>> {
    let found = expr_result_type(s, expr)?;
    if let Some(desc) = found.desc {
        return Ok(desc);
    }
    let oid = expr_type(s, expr)?;
    let message = match oid {
        t::RECORDOID => "record type has not been registered".to_owned(),
        _ => format!("type {} is not composite", format_type_be(s, oid)?),
    };
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
}
