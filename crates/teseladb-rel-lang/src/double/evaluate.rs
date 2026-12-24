//! The values of the expressions of `super::sql`, and the conversions between types.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record, states,
};
use teseladb_rel_nodes::*;

use super::sql::{io_param, through_text, type_of};
use crate::types;

/// `Pipeline::evaluate`. A parameter is the column with its number, so that the double of `Spi` uses it too.
pub fn evaluate(s: &mut Session, node: &Node, row: &Row) -> SqlResult<Option<Datum>> {
    let all = |s: &mut Session, args: &[Node]| -> SqlResult<Vec<Option<Datum>>> {
        args.iter().map(|a| evaluate(s, a, row)).collect()
    };
    let one = |arg: &Option<Node>| arg.clone().expect("an argument");
    match node {
        Node::Const(c) => Ok(c.constvalue.clone()),
        Node::Var(v) => Ok(row.0[v.varattno as usize - 1].clone()),
        Node::Param(p) => Ok(row.0[p.paramid as usize - 1].clone()),
        Node::FieldSelect(f) => {
            let Some(value) = evaluate(s, &one(&f.arg), row)? else { return Ok(None) };
            Ok(record::deform(s, &value)?.1.0[f.fieldnum as usize - 1].clone())
        }
        Node::OpExpr(e) => {
            let args = all(s, &e.args)?;
            s.call(e.opfuncid, e.inputcollid, &args)
        }
        Node::FuncExpr(e) => {
            let args = all(s, &e.args)?;
            s.call(e.funcid, e.inputcollid, &args)
        }
        Node::RelabelType(e) => Ok(evaluate(s, &one(&e.arg), row)?.map(|v| match v {
            Datum::Int4(n) if e.resulttype == pg_type::OIDOID => Oid(n as u32).into(),
            v => v,
        })),
        Node::CollateExpr(e) => evaluate(s, &one(&e.arg), row),
        Node::List(all) => all.iter().try_fold(Some(Datum::Bool(true)), |known, one| {
            Ok(match (known, evaluate(s, one, row)?) {
                (Some(Datum::Bool(false)), _) | (_, Some(Datum::Bool(false))) => Some(false.into()),
                (None, _) | (_, None) => None,
                _ => Some(true.into()),
            })
        }),
        Node::ScalarArrayOpExpr(e) => {
            let args = all(s, &e.args)?;
            let (Some(value), Some(array)) = (&args[0], &args[1]) else { return Ok(None) };
            let of = s.type_info(type_of(&e.args[1]))?.element;
            let layout = s.type_info(of)?.layout;
            let array = teseladb_rel_core::array::Array::from_datum(array, layout)?;
            let mut unknown = false;
            for element in &array.values {
                let given = [Some(value.clone()), element.clone()];
                match s.call(e.opfuncid, e.inputcollid, &given)? {
                    Some(met) if met.as_bool()? == e.use_or => return Ok(Some(e.use_or.into())),
                    None => unknown = true,
                    _ => {}
                }
            }
            Ok((!unknown).then(|| (!e.use_or).into()))
        }
        Node::NullTest(t) => {
            let is_null = evaluate(s, &one(&t.arg), row)?.is_none();
            Ok(Some((is_null == (t.nulltesttype == NullTestType::IsNull)).into()))
        }
        Node::BoolExpr(b) => {
            let mut unknown = false;
            // What decides the result of the whole.
            let decides = b.boolop == BoolExprType::OrExpr;
            for arg in &b.args {
                let value = evaluate(s, arg, row)?.map(|v| v.as_bool()).transpose()?;
                match value {
                    Some(value) if b.boolop == BoolExprType::NotExpr => {
                        return Ok(Some((!value).into()));
                    }
                    Some(value) if value == decides => return Ok(Some(value.into())),
                    None => unknown = true,
                    _ => {}
                }
            }
            Ok((!unknown).then(|| (!decides).into()))
        }
        Node::CoerceViaIO(c) => {
            let arg = one(&c.arg);
            let output = s.type_info(type_of(&arg))?.io[1];
            let input = s.type_info(c.resulttype)?;
            let value = evaluate(s, &arg, row)?;
            let text = s.call(output, Oid::INVALID, &[value])?;
            let args = [text, Some(io_param(&input).into()), Some((-1i32).into())];
            s.call(input.io[0], Oid::INVALID, &args)
        }
        Node::CoerceToDomain(c) => {
            let value = evaluate(s, &one(&c.arg), row)?;
            let info = s.type_info(c.resulttype)?;
            if value.is_none() && info.row.bool(pg_type::TYPNOTNULL)? {
                let name = info.row.str(pg_type::TYPNAME)?;
                let message = format!("domain {name} does not allow null values");
                return Err(SqlError::new(states::NOT_NULL_VIOLATION, message));
            }
            Ok(value)
        }
        Node::RowExpr(r) => {
            let values = all(s, &r.args)?;
            if r.row_typeid != pg_type::RECORDOID {
                let desc = record::row_type(s, r.row_typeid, -1)?;
                return record::form(s, &desc, Row(values)).map(Some);
            }
            let names = r.colnames.iter().filter_map(Node::as_string);
            let column =
                |(name, arg): (&str, &Node)| Attribute::new(name, type_of(arg), -1, Oid::INVALID);
            let desc = TupleDesc::new(names.zip(&r.args).map(column).collect());
            let desc = record::bless(s, &desc);
            record::form(s, &desc, Row(values)).map(Some)
        }
        Node::ArrayExpr(a) => {
            let values = all(s, &a.elements)?;
            let layout = s.type_info(a.element_typeid)?.layout;
            let array = teseladb_rel_core::array::Array::vector(a.element_typeid, values);
            array.to_datum(layout).map(Some)
        }
        other => panic!("the double does not evaluate {other:?}"),
    }
}

/// The conversions of the double: those of the domains and, to assign, any type to `text`.
pub fn coerce(
    s: &mut Session,
    node: Node,
    from: Oid,
    (to, _): (Oid, i32),
    how: CoercionContext,
) -> SqlResult<Option<Node>> {
    if from == to {
        return Ok(Some(node));
    }
    if how == CoercionContext::CoercionAssignment && to == pg_type::TEXTOID {
        return Ok(Some(through_text(node, to).node));
    }
    let base = types::base_type(s, to)?;
    if base == to {
        return Ok(None);
    }
    let arg = Some(if from == base { node } else { through_text(node, base).node });
    let domain = CoerceToDomain { arg, resulttype: to, ..CoerceToDomain::default() };
    Ok(Some(Node::CoerceToDomain(Box::new(domain))))
}
